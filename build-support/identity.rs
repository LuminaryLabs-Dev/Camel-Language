// Shared by CLI, compatibility alias, Studio and Setup. A plain developer build
// can report an unknown source; verified packaging rejects unknown or stale IDs.
pub(super) fn handle_build_info(args: &[String]) {
    if !args.first().is_some_and(|arg| arg == "--build-info") {
        return;
    }
    if args.len() != 2 {
        eprintln!("Usage: --build-info <output.json>");
        std::process::exit(1);
    }
    let identity = serde_json::json!({
        "schema": "camel.build-info.v1",
        "component": env!("CARGO_BIN_NAME"),
        "version": env!("CARGO_PKG_VERSION"),
        "sourceRevision": option_env!("CAMEL_BUILD_SOURCE"),
        "rustc": env!("CAMEL_BUILD_RUSTC"),
        "target": env!("CAMEL_BUILD_TARGET")
    });
    let result = serde_json::to_vec_pretty(&identity)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(&args[1], bytes));
    if let Err(error) = result {
        eprintln!("Could not write build identity: {error}");
        std::process::exit(1);
    }
    std::process::exit(0);
}
