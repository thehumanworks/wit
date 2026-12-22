use crate::operations::{
    AstArgs, AstItem, ContextArgs, ContextItem, FindRepositoriesArgs, ListArgs, ListResponse,
    OpenArgs, OpenResponse, OperationContext, Page, ReadArgs, ReadResponse, RefItem, RefsArgs,
    RepositoryItem, SearchCodeArgs, SearchItem, WitOperations,
};
use schemars::{JsonSchema, schema_for};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::BTreeMap, fmt};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationClass {
    Discovery,
    Snapshot,
    Read,
    Search,
}

#[derive(Clone, Copy)]
pub struct OperationDescriptor {
    pub name: &'static str,
    pub code_method: &'static str,
    pub code_signature: &'static str,
    pub code_example: &'static str,
    pub description: &'static str,
    pub classification: OperationClass,
    pub dispatch_target: DispatchTarget,
    pub input_type: &'static str,
    pub output_type: &'static str,
    input_schema: fn() -> Value,
    output_schema: fn() -> Value,
}

impl OperationDescriptor {
    pub fn input_schema(&self) -> Value {
        (self.input_schema)()
    }

    pub fn output_schema(&self) -> Value {
        (self.output_schema)()
    }
}

impl fmt::Debug for OperationDescriptor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OperationDescriptor")
            .field("name", &self.name)
            .field("code_method", &self.code_method)
            .field("description", &self.description)
            .field("classification", &self.classification)
            .field("dispatch_target", &self.dispatch_target)
            .field("input_type", &self.input_type)
            .field("output_type", &self.output_type)
            .finish_non_exhaustive()
    }
}

fn json_schema<T: JsonSchema>() -> Value {
    serde_json::to_value(schema_for!(T)).expect("Rust operation schemas must serialize")
}

macro_rules! declare_operations {
    ($(
        $target:ident {
            name: $name:literal,
            code_method: $code_method:literal,
            code_args: $code_args:literal,
            code_example: $code_example:literal,
            description: $description:literal,
            classification: $classification:ident,
            handler: $handler:ident,
            input: $input:ty,
            output: $output:ty $(,)?
        }
    ),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum DispatchTarget {
            $($target),+
        }

        /// The sole declaration of wit operations shared by direct MCP and Code Mode.
        pub static OPERATIONS: &[OperationDescriptor] = &[
            $(OperationDescriptor {
                name: $name,
                code_method: $code_method,
                code_signature: concat!($code_method, $code_args),
                code_example: concat!("await codemode.wit.", $code_method, $code_example),
                description: $description,
                classification: OperationClass::$classification,
                dispatch_target: DispatchTarget::$target,
                input_type: stringify!($input),
                output_type: stringify!($output),
                input_schema: json_schema::<$input>,
                output_schema: json_schema::<$output>,
            }),+
        ];

        impl WitOperations {
            pub async fn dispatch(
                &self,
                context: &OperationContext,
                name: &str,
                arguments: Value,
            ) -> Result<Value, OperationDispatchError> {
                let descriptor =
                    operation(name).ok_or_else(|| OperationDispatchError::unknown(name))?;
                match descriptor.dispatch_target {
                    $(DispatchTarget::$target => encode(
                        name,
                        self.$handler(context, decode::<$input>(descriptor, arguments)?)
                            .await
                            .map_err(|error| OperationDispatchError::failed(name, error))?,
                    )),+
                }
            }
        }
    };
}

declare_operations! {
    FindRepositories {
        name: "wit_find_repositories",
        code_method: "findRepositories",
        code_args: "({ pattern?, lang?, query?, cursor?, max_items?, max_bytes? })",
        code_example: "({ pattern: 'ratatuizilla', max_items: 5 })",
        description: "Discover GitHub repositories when owner/repo is unknown; for fuzzy names use pattern plus a small max_items (for example { pattern: 'ratatuizilla', max_items: 5 }), then call open",
        classification: Discovery,
        handler: find_repositories,
        input: FindRepositoriesArgs,
        output: Page<RepositoryItem>,
    },
    Refs {
        name: "wit_refs",
        code_method: "refs",
        code_args: "({ repo, ref?, cursor?, max_items?, max_bytes? })",
        code_example: "({ repo: 'owner/repo', max_items: 20 })",
        description: "Discover default branch, branches, and tags, or resolve one ref before opening an immutable snapshot",
        classification: Discovery,
        handler: refs,
        input: RefsArgs,
        output: Page<RefItem>,
    },
    Open {
        name: "wit_open",
        code_method: "open",
        code_args: "({ repo, ref?, freshness?, dependency?, from? })",
        code_example: "({ repo: 'owner/repo' })",
        description: "Pin a repository or its locked Cargo or npm dependency. Reuse snapshot_id for reads at that commit",
        classification: Snapshot,
        handler: open,
        input: OpenArgs,
        output: OpenResponse,
    },
    List {
        name: "wit_list",
        code_method: "list",
        code_args: "({ snapshot_id, path?, depth?, format?: 'structured' | 'paths', cursor?, max_items?, max_bytes? })",
        code_example: "({ snapshot_id, path: 'src', depth: 2, format: 'paths' })",
        description: "List bounded repository structure from a snapshot with explicit depth; use format: 'paths' for a compact paths-only result",
        classification: Read,
        handler: list,
        input: ListArgs,
        output: ListResponse,
    },
    SearchCode {
        name: "wit_search_code",
        code_method: "searchCode",
        code_args: "({ snapshot_id, queries, path_prefix?, glob?, globs?, exclude?, go_target?, context_lines?, function_context?, show_skipped?, cursor?, max_results?, max_bytes? })",
        code_example: "({ snapshot_id, queries: ['pub struct'], path_prefix: 'src', exclude: ['**/tests/**'] })",
        description: "Search regexes, first hit per term before repeats. […] marks cuts on long lines. Check coverage before concluding absence. Retry an oversized file alone in path_prefix (up to 16 MiB).",
        classification: Search,
        handler: search_code,
        input: SearchCodeArgs,
        output: Page<SearchItem>,
    },
    Read {
        name: "wit_read",
        code_method: "read",
        code_args: "({ snapshot_id, path, start_line?, end_line?, format?: 'text' | 'lines' | 'structured', cursor?, max_lines?, max_bytes? })",
        code_example: "({ snapshot_id, path: 'README.md', start_line: 1, end_line: 80 })",
        description: "Read original lines by one-based inclusive range in files up to 16 MiB. In-repo links cite the destination.",
        classification: Read,
        handler: read,
        input: ReadArgs,
        output: ReadResponse,
    },
    Ast {
        name: "wit_ast",
        code_method: "ast",
        code_args: "({ snapshot_id, mode?: 'symbols' | 'query', path?, language?, go_target?, query?, kinds?, name?, member?, export?, globs?, exclude?, max_files?, show_skipped?, cursor?, max_items?, max_bytes? })",
        code_example: "({ snapshot_id, path: 'src', kinds: ['fn'], name: '^render$' })",
        description: "Find ranges by name regex or exact member (Type.method, direct declarations only), trace a Python export or run a tree-sitter query. Check coverage.candidates_only before inferring absence.",
        classification: Search,
        handler: ast,
        input: AstArgs,
        output: Page<AstItem>,
    },
    Context {
        name: "wit_context",
        code_method: "context",
        code_args: "({ snapshot_id, queries?, pair_tests?, traceback?, globs?, context_lines?, show_skipped?, cursor?, max_results?, max_bytes? })",
        code_example: "({ snapshot_id, queries: ['backend'], max_results: 10 })",
        description: "Rank source snippets across files. Use pair_tests for one identifier and its test, or traceback for Python crash frames.",
        classification: Search,
        handler: context,
        input: ContextArgs,
        output: Page<ContextItem>,
    },
}

/// Compile this catalog into the isolated worker. Its method dispatch and
/// progressive help are built from the same records as the parent router.
pub fn render_worker_methods() -> String {
    let methods: Vec<_> = OPERATIONS
        .iter()
        .map(|op| {
            serde_json::json!({
                "operation": op.name,
                "name": op.code_method,
                "signature": op.code_signature,
                "description": op.description,
                "example": op.code_example,
            })
        })
        .collect();
    serde_json::to_string_pretty(&methods).expect("static method catalog is serializable") + "\n"
}

pub fn operation(name: &str) -> Option<&'static OperationDescriptor> {
    OPERATIONS.iter().find(|operation| operation.name == name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchErrorCode {
    UnknownOperation,
    InvalidArguments,
    OperationFailed,
    SerializationFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperationDispatchError {
    pub code: DispatchErrorCode,
    pub operation: String,
    pub message: String,
}

impl OperationDispatchError {
    fn unknown(operation: &str) -> Self {
        Self {
            code: DispatchErrorCode::UnknownOperation,
            operation: operation.to_string(),
            message: "unknown wit operation".to_string(),
        }
    }

    fn invalid(operation: &str, detail: &serde_json::Error) -> Self {
        Self {
            code: DispatchErrorCode::InvalidArguments,
            operation: operation.to_string(),
            message: format!("arguments do not match the operation schema: {detail}"),
        }
    }

    fn failed(operation: &str, message: String) -> Self {
        Self {
            code: DispatchErrorCode::OperationFailed,
            operation: operation.to_string(),
            message,
        }
    }

    fn serialization(operation: &str) -> Self {
        Self {
            code: DispatchErrorCode::SerializationFailed,
            operation: operation.to_string(),
            message: "operation result could not be serialized".to_string(),
        }
    }
}

impl fmt::Display for OperationDispatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.operation, self.message)
    }
}

impl std::error::Error for OperationDispatchError {}

fn decode<T: DeserializeOwned>(
    descriptor: &OperationDescriptor,
    arguments: Value,
) -> Result<T, OperationDispatchError> {
    let first = match serde_json::from_value(arguments.clone()) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    // Many models send numbers and booleans as strings ({"depth": "2"}). In round 8 of the agent
    // eval a third of one model's MCP calls did, and every one failed. Retry once with those
    // strings converted where the schema allows only a number or a boolean.
    if let Some(coerced) = coerce_scalar_strings(&descriptor.input_schema(), &arguments)
        && let Ok(value) = serde_json::from_value(coerced)
    {
        return Ok(value);
    }
    Err(OperationDispatchError::invalid(descriptor.name, &first))
}

/// Converts top-level string arguments to numbers or booleans when the property's schema type
/// allows that scalar and not a string. Returns `None` when nothing changed.
fn coerce_scalar_strings(schema: &Value, arguments: &Value) -> Option<Value> {
    let properties = schema.get("properties")?.as_object()?;
    let mut arguments = arguments.as_object()?.clone();
    let mut changed = false;
    for (key, value) in arguments.iter_mut() {
        let Value::String(text) = value else {
            continue;
        };
        let types: Vec<&str> = match properties.get(key).and_then(|p| p.get("type")) {
            Some(Value::String(kind)) => vec![kind.as_str()],
            Some(Value::Array(kinds)) => kinds.iter().filter_map(Value::as_str).collect(),
            _ => continue,
        };
        if types.contains(&"string") {
            continue;
        }
        let text = text.trim();
        let replacement = if types.contains(&"integer") {
            text.parse::<i64>().ok().map(Value::from)
        } else if types.contains(&"number") {
            text.parse::<f64>().ok().map(Value::from)
        } else {
            None
        };
        let replacement = replacement.or_else(|| {
            types
                .contains(&"boolean")
                .then(|| text.parse::<bool>().ok().map(Value::Bool))
                .flatten()
        });
        if let Some(replacement) = replacement {
            *value = replacement;
            changed = true;
        }
    }
    changed.then_some(Value::Object(arguments))
}

fn encode<T: Serialize>(name: &str, result: T) -> Result<Value, OperationDispatchError> {
    serde_json::to_value(result).map_err(|_| OperationDispatchError::serialization(name))
}

pub fn render_typescript_declarations() -> String {
    let mut definitions = BTreeMap::<String, Value>::new();
    let mut roots = Vec::new();
    for operation in OPERATIONS {
        let input_name = format!("{}Input", pascal_case(operation.code_method));
        let output_name = format!("{}Result", pascal_case(operation.code_method));
        let input_schema = operation.input_schema();
        let output_schema = operation.output_schema();
        collect_definitions(&input_schema, &mut definitions);
        collect_definitions(&output_schema, &mut definitions);
        roots.push((
            operation,
            input_name,
            input_schema,
            output_name,
            output_schema,
        ));
    }

    let mut rendered =
        String::from("// Generated from Rust operation contracts. Do not edit by hand.\n\n");
    for (name, schema) in definitions {
        rendered.push_str(&format!("export type {name} = {};\n\n", ts_type(&schema)));
    }
    for (_, input_name, input_schema, output_name, output_schema) in &roots {
        rendered.push_str(&format!(
            "export type {input_name} = {};\n\n",
            ts_type(input_schema)
        ));
        rendered.push_str(&format!(
            "export type {output_name} = {};\n\n",
            ts_type(output_schema)
        ));
    }
    let methods = OPERATIONS
        .iter()
        .map(|op| format!("{:?}", op.code_method))
        .collect::<Vec<_>>()
        .join(" | ");
    rendered.push_str(&format!("export type WitCodeModeMethod = {methods};\n\n"));
    rendered.push_str(
        "export type WitCodeModeHelpEntry = { name: WitCodeModeMethod; signature: string; description: string; example: string };\n\n",
    );
    rendered.push_str(
        "export type WitCodeModeHelp = { namespace: \"codemode.wit\"; methods: Array<WitCodeModeHelpEntry>; limits: { final_result_bytes: number; host_result_bytes: number }; guidance: string };\n\n",
    );
    rendered.push_str("export interface WitCodeModeApi {\n");
    rendered.push_str(
        "  /** List all methods and signatures, or describe one method without a host call. */\n  help(): WitCodeModeHelp;\n  help(method: WitCodeModeMethod): WitCodeModeHelpEntry;\n",
    );
    for (operation, input_name, _, output_name, _) in &roots {
        rendered.push_str(&format!("  /** {} */\n", operation.description));
        match operation.code_method {
            "list" => rendered.push_str(
                "  list(arguments: ListInput & { format: \"paths\" }): Promise<CompactListPage>;\n  list(arguments: ListInput & { format?: \"structured\" }): Promise<StructuredListPage>;\n",
            ),
            "read" => rendered.push_str(
                "  read(arguments: ReadInput & { format: \"structured\" }): Promise<StructuredReadPage>;\n  read(arguments: ReadInput & { format: \"lines\" }): Promise<CompactReadLinesPage>;\n  read(arguments: ReadInput & { format?: \"text\" }): Promise<CompactReadTextPage>;\n",
            ),
            _ => rendered.push_str(&format!(
                "  {}(arguments: {}): Promise<{}>;\n",
                operation.code_method, input_name, output_name
            )),
        }
    }
    rendered.push_str("}\n\n");
    rendered.push_str(
        "export {};\n\ndeclare global {\n  const codemode: {\n    readonly wit: WitCodeModeApi;\n  };\n}\n",
    );
    rendered
}

fn collect_definitions(schema: &Value, definitions: &mut BTreeMap<String, Value>) {
    if let Some(items) = schema.get("$defs").and_then(Value::as_object) {
        for (name, value) in items {
            if let Some(previous) = definitions.insert(name.clone(), value.clone()) {
                assert_eq!(
                    previous, *value,
                    "conflicting JSON Schema definition {name}"
                );
            }
        }
    }
}

fn pascal_case(value: &str) -> String {
    let mut result = String::new();
    let mut uppercase = true;
    for character in value.chars() {
        if character == '_' || character == '-' {
            uppercase = true;
        } else if uppercase {
            result.extend(character.to_uppercase());
            uppercase = false;
        } else {
            result.push(character);
        }
    }
    result
}

fn ts_type(schema: &Value) -> String {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return reference
            .rsplit('/')
            .next()
            .unwrap_or("unknown")
            .to_string();
    }
    if let Some(value) = schema.get("const") {
        return json_literal(value);
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        return values
            .iter()
            .map(json_literal)
            .collect::<Vec<_>>()
            .join(" | ");
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(values) = schema.get(key).and_then(Value::as_array) {
            return values.iter().map(ts_type).collect::<Vec<_>>().join(" | ");
        }
    }
    if let Some(values) = schema.get("allOf").and_then(Value::as_array) {
        return values.iter().map(ts_type).collect::<Vec<_>>().join(" & ");
    }
    if let Some(types) = schema.get("type").and_then(Value::as_array) {
        return types
            .iter()
            .map(|value| match value.as_str() {
                Some("null") => "null".to_string(),
                Some("boolean") => "boolean".to_string(),
                Some("integer" | "number") => "number".to_string(),
                Some("string") => "string".to_string(),
                Some("array") => format!(
                    "Array<{}>",
                    schema
                        .get("items")
                        .map(ts_type)
                        .unwrap_or_else(|| "unknown".to_string())
                ),
                Some("object") => object_type(schema),
                _ => "unknown".to_string(),
            })
            .collect::<Vec<_>>()
            .join(" | ");
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("null") => "null".to_string(),
        Some("boolean") => "boolean".to_string(),
        Some("integer" | "number") => "number".to_string(),
        Some("string") => "string".to_string(),
        Some("array") => format!(
            "Array<{}>",
            schema
                .get("items")
                .map(ts_type)
                .unwrap_or_else(|| "unknown".to_string())
        ),
        Some("object") => object_type(schema),
        _ if schema.get("properties").is_some() => object_type(schema),
        _ => "unknown".to_string(),
    }
}

fn object_type(schema: &Value) -> String {
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return schema
            .get("additionalProperties")
            .filter(|value| !value.is_boolean())
            .map(|value| format!("Record<string, {}>", ts_type(value)))
            .unwrap_or_else(|| "Record<string, unknown>".to_string());
    };
    let mut fields = properties.iter().collect::<Vec<_>>();
    fields.sort_by_key(|(name, _)| *name);
    let body = fields
        .into_iter()
        .map(|(name, value)| {
            let optional = if required.contains(name.as_str()) {
                ""
            } else {
                "?"
            };
            format!("{name}{optional}: {}", ts_type(value))
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!("{{ {body} }}")
}

fn json_literal(value: &Value) -> String {
    serde_json::to_string(value).expect("JSON Schema literals must serialize")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_and_boolean_strings_are_coerced_only_where_the_schema_allows() {
        let list = operation("wit_list").unwrap();
        let args: ListArgs = decode(
            list,
            json!({"snapshot_id": "o/r@1", "path": "2024", "depth": "3", "include_rendered_text": "true"}),
        )
        .unwrap();
        assert_eq!(args.depth, Some(3));
        assert_eq!(args.path.as_deref(), Some("2024"));
        assert!(args.include_rendered_text);
        let error = decode::<ListArgs>(list, json!({"snapshot_id": "o/r@1", "depth": "two"}))
            .err()
            .unwrap();
        assert!(
            error.message.contains("expected usize"),
            "{}",
            error.message
        );
    }

    #[test]
    fn registry_operation_names_and_code_methods_are_unique() {
        let names = OPERATIONS
            .iter()
            .map(|entry| entry.name)
            .collect::<Vec<_>>();
        let unique = names.iter().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(unique.len(), OPERATIONS.len());
        let code_methods = OPERATIONS
            .iter()
            .map(|entry| entry.code_method)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(code_methods.len(), OPERATIONS.len());
    }

    #[tokio::test]
    async fn dispatch_errors_are_structured_and_stable() {
        let operations = WitOperations::new();
        assert_eq!(
            serde_json::to_value(
                operations
                    .dispatch(&OperationContext::default(), "wit_missing", json!({}))
                    .await
                    .unwrap_err()
            )
            .unwrap(),
            json!({
                "code": "unknown_operation",
                "operation": "wit_missing",
                "message": "unknown wit operation"
            })
        );
        assert_eq!(
            serde_json::to_value(
                operations
                    .dispatch(
                        &OperationContext::default(),
                        "wit_open",
                        json!({"repo": 42})
                    )
                    .await
                    .unwrap_err()
            )
            .unwrap(),
            json!({
                "code": "invalid_arguments",
                "operation": "wit_open",
                "message": "arguments do not match the operation schema: invalid type: integer `42`, expected a string"
            })
        );
    }

    #[test]
    fn worker_routes_and_help_match_the_parent_registry() {
        let compiled: Value =
            serde_json::from_str(wit_quickjs_spike::worker::CODE_METHODS).unwrap();
        assert_eq!(
            compiled,
            serde_json::from_str::<Value>(&render_worker_methods()).unwrap(),
            "run scripts/generate_codemode_declarations.sh"
        );
        let host: Vec<_> = OPERATIONS
            .iter()
            .map(|op| (op.name, op.code_method))
            .collect();
        let mut worker = host.clone();
        worker.reverse();
        use wit_contracts::mcp::{Surface, surface};
        assert!(matches!(surface(false, &host, &[]), Some(Surface::Direct)));
        assert!(matches!(surface(true, &host, &worker), Some(Surface::Code)));
        let first = worker[0].1;
        worker[0].1 = worker[1].1;
        worker[1].1 = first;
        assert!(surface(true, &host, &worker).is_none(), "swapped methods");
        worker.clone_from(&host);
        worker.retain(|(tool, _)| *tool != "wit_ast");
        assert!(
            surface(true, &host, &worker).is_none(),
            "missing worker method"
        );
        assert!(
            surface(false, &worker, &host).is_none(),
            "missing host operation"
        );
    }

    #[test]
    fn checked_in_typescript_declarations_match_registry() {
        assert_eq!(
            include_str!("../codemode.wit.d.ts"),
            render_typescript_declarations(),
            "run scripts/generate_codemode_declarations.sh"
        );
    }
}
