fn main() {
    let output = if std::env::args().nth(1).as_deref() == Some("--worker") {
        wit::operation_registry::render_worker_methods()
    } else {
        wit::operation_registry::render_typescript_declarations()
    };
    print!("{output}");
}
