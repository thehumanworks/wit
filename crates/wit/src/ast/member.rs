//! Exact declared methods. The enclosing outline is not enough: an object
//! literal may be inside a class, and Go receivers are outside their type.
use super::{AstLanguage, node_text};
use std::str::FromStr;
use tree_sitter::Node;

#[derive(Debug, Clone)]
pub struct Member {
    pub(super) owner: String,
    pub(super) method: String,
}

impl FromStr for Member {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let identifier = |part: &str| {
            let mut chars = part.chars();
            chars
                .next()
                .is_some_and(|c| c == '_' || c == '$' || c.is_alphabetic())
                && chars.all(|c| c == '_' || c == '$' || c.is_alphanumeric())
        };
        let (owner, method) = value
            .split_once('.')
            .or_else(|| value.split_once("::"))
            .filter(|(a, b)| identifier(a) && identifier(b))
            .ok_or("member requires Type.method or Type::method with two exact identifiers")?;
        Ok(Self {
            owner: owner.into(),
            method: method.into(),
        })
    }
}

impl Member {
    pub(super) fn matches(
        &self,
        lang: AstLanguage,
        def: Node<'_>,
        source: &str,
        name: &str,
    ) -> bool {
        // Avoid walking ancestors of unrelated definitions.
        if name != self.method {
            return false;
        }
        let declared = declaring_type(lang, def).map(|node| node_text(node, source));
        wit_contracts::ast::member(&self.owner, &self.method, declared, name)
    }
}

// Inspect the immediate syntax, never search the signature or climb past
// an intervening function, object literal, anonymous class or nested type.
fn declaring_type(lang: AstLanguage, def: Node<'_>) -> Option<Node<'_>> {
    use AstLanguage::*;
    match (lang, def.kind()) {
        (Go, "method_declaration") => {
            let receiver = def.child_by_field_name("receiver")?;
            let parameter = receiver
                .named_children(&mut receiver.walk())
                .find(|n| n.kind() == "parameter_declaration")?;
            let mut ty = parameter.child_by_field_name("type")?;
            if ty.kind() == "pointer_type" {
                ty = ty.named_children(&mut ty.walk()).find(|n| !n.is_extra())?;
            }
            named_type(ty)
        }
        (Rust, "function_item" | "function_signature_item") => {
            let item = def.parent()?.parent()?;
            match item.kind() {
                "impl_item" => named_type(item.child_by_field_name("type")?),
                "trait_item" => item.child_by_field_name("name"),
                _ => None,
            }
        }
        (Python, "function_definition") => {
            let mut block = def.parent()?;
            if block.kind() == "decorated_definition" {
                block = block.parent()?;
            }
            let class = block.parent()?;
            if block.kind() != "block" || class.kind() != "class_definition" {
                return None;
            }
            class.child_by_field_name("name")
        }
        (
            JavaScript | TypeScript | Tsx,
            "method_definition" | "method_signature" | "abstract_method_signature",
        )
        | (Java, "method_declaration" | "constructor_declaration") => {
            let mut body = def.parent()?;
            if body.kind() == "enum_body_declarations" {
                body = body.parent()?;
            }
            let class = body.parent()?;
            match class.kind() {
                "class_declaration"
                | "interface_declaration"
                | "abstract_class_declaration"
                | "enum_declaration"
                | "record_declaration" => class.child_by_field_name("name"),
                _ => None,
            }
        }
        _ => None,
    }
}

// Keep the declared base identifier, e.g. Iter in impl<T> Trait for m::Iter<T>.
// Neither the trait name nor a type argument owns the implementation.
fn named_type(mut ty: Node<'_>) -> Option<Node<'_>> {
    if ty.kind() == "generic_type" {
        ty = ty.child_by_field_name("type")?;
    }
    match ty.kind() {
        "scoped_type_identifier" => ty.child_by_field_name("name"),
        "type_identifier" | "primitive_type" => Some(ty),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{AstLanguage::*, AstSymbol, SymbolFilter, symbols};

    fn selected(lang: AstLanguage, source: &str, member: &str) -> Vec<AstSymbol> {
        let filter = SymbolFilter {
            member: Some(member.parse().unwrap()),
            ..Default::default()
        };
        symbols(lang, source, &filter).unwrap()
    }

    #[test]
    fn member_syntax_is_exact_and_only_a_safe_method_can_be_a_search_hint() {
        for invalid in [
            "",
            "run",
            "Job.",
            ".run",
            "J.*",
            "J::^run$",
            "pkg.Job.run",
            "J:run",
            "J:::run",
            "J...run",
            "Job.run repo:other/r",
            "Job.3",
            "Job.run\n",
        ] {
            assert!(invalid.parse::<Member>().is_err(), "{invalid:?}");
        }
        for (query, hint) in [
            ("Job.run", Some("run")),
            ("Job::run", Some("run")),
            ("Job.读取", None),
            ("$Model.$save", None),
        ] {
            let f = SymbolFilter {
                member: Some(query.parse().unwrap()),
                ..Default::default()
            };
            assert_eq!(f.hint_name(), hint);
        }
    }

    #[test]
    fn python_uses_the_declaring_class_and_preserves_decorated_overloads() {
        let src = "def read(): pass\nclass A:\n @overload\n def read(self): ...\n async def read(self):\n  def read(): pass\n class B:\n  def read(self): pass\nclass C(A): pass\nclass 文:\n def 读取(self): pass\n";
        let items = selected(Python, src, "A.read");
        assert_eq!(
            items.iter().map(|s| s.start_line).collect::<Vec<_>>(),
            [4, 5]
        );
        assert!(
            items
                .iter()
                .all(|s| s.parent.as_deref() == Some("A") && s.depth == 1)
        );
        assert_eq!(selected(Python, src, "B.read")[0].depth, 2);
        assert_eq!(selected(Python, src, "文.读取")[0].start_line, 11);
        for name in ["C.read", "read.read", "A.Read", "a.read"] {
            assert!(selected(Python, src, name).is_empty());
        }
    }

    #[test]
    fn class_methods_do_not_capture_object_literals_or_anonymous_classes() {
        for lang in [JavaScript, TypeScript, Tsx] {
            let src =
                "class A {\n field = { run() {} };\n static run() {}\n}\nclass B extends A {}\n";
            let matches = selected(lang, src, "A.run");
            assert_eq!(matches.len(), 1);
            assert_eq!(matches[0].start_line, 3);
            assert!(selected(lang, src, "B.run").is_empty());
        }
        let ts = "interface A { run(): void; }\nabstract class B { abstract run(): void; }";
        assert_eq!(selected(TypeScript, ts, "A.run")[0].start_line, 1);
        assert_eq!(selected(TypeScript, ts, "B.run")[0].start_line, 2);
        let java = "class A {\n Runnable r = new Runnable() { public void run() {} };\n class B { void run() {} }\n void run(int i) {}\n void run(String s) {}\n}";
        let methods = selected(Java, java, "A.run");
        assert_eq!(
            methods.iter().map(|m| m.start_line).collect::<Vec<_>>(),
            [4, 5]
        );
        assert_eq!(selected(Java, java, "B.run")[0].start_line, 3);
    }

    #[test]
    fn rust_matches_the_impl_target_and_retains_the_trait_as_evidence() {
        let src = "trait A { fn run(&self); }\nimpl<T> A for m::Job<T> {\n fn run(&self) { fn run() {} }\n}\nimpl Job<u8> { fn new() {} }\nimpl A for Other<Job> { fn run(&self) {} }\nfn run() {}";
        let methods = selected(Rust, src, "Job::run");
        assert_eq!(methods.len(), 1);
        assert_eq!(methods[0].parent.as_deref(), Some("A for m::Job<T>"));
        assert_eq!(selected(Rust, src, "A::run").len(), 1);
        assert_eq!(selected(Rust, src, "Job::new")[0].start_line, 5);
        assert!(selected(Rust, src, "T::run").is_empty());
        assert!(selected(C, "void run() {}", "Job.run").is_empty());
    }

    #[test]
    fn go_uses_the_receiver_type_even_when_it_is_unnamed_or_generic() {
        let src = "package p\nfunc (p *Job[T]) Run() {}\nfunc (Job[T]) Read() {}\nfunc (Job *Other) Run() {}\nfunc Run() {}";
        let found = selected(Go, src, "Job.Run");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].parent.as_deref(), Some("Job"));
        assert_eq!(found[0].start_line, 2);
        assert_eq!(selected(Go, src, "Job.Read")[0].start_line, 3);
        assert_eq!(selected(Go, src, "Other.Run")[0].start_line, 4);
        assert!(selected(Go, src, "p.Run").is_empty());
    }
}
