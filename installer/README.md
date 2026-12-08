# Camel Setup

Native graphical installation wizard for Windows, macOS, and Linux. The distributable includes the wizard executable, a platform/architecture manifest, and checksummed Camel binaries. The end user does not need Rust or Cargo.

See [installation instructions](../docs/INSTALLATION.md).

## Build

```powershell
./scripts/set-build-context.ps1 -InstallToolchain
cargo build --release --manifest-path runtime/Cargo.toml --locked
cargo build --release --manifest-path installer/Cargo.toml --locked
# Optional native IDE:
cargo build --release --manifest-path studio/Cargo.toml --locked
pwsh ./scripts/package-preview.ps1 -IncludeStudio
```

Archive names include OS and architecture. Verified packaging requires a clean full-history checkout, Python 3.11+, the pinned compiler and native executables whose `--build-info` reports the current source, version and target. See the installation guide for the build receipt contract. The current 0.3.1 candidate targets Windows only; its distribution workflow builds and verifies the revision-specific Windows archive, publishes its checksum and candidate receipt as CI artifacts, and does not publish releases or change repository visibility. See the [download and archive index](../Camel/dist/README.md) for historical releases and the retention policy.

## Ownership and failure behavior

- `bundle.rs` validates platform, file paths, and SHA-256 checksums. These detect corruption; they are not publisher signatures.
- `install.rs` owns staging, executable validation, receipts, replacement, and recovery. It refuses unrelated nonempty directories and installation inside the extracted bundle. Close running Camel/Studio processes before upgrading on Windows.
- `path.rs` stages per-user PATH changes and restores prior values if applying them fails. Windows uses the user environment variable through .NET. Unix uses managed blocks in shell configuration files and a fish snippet. Dotfile symlinks and unrelated configuration are preserved.
- `ui.rs` owns one worker and one wizard page at a time. Installation starts only after Review. Closing is blocked while its worker commits files and PATH.

Installation and PATH changes span multiple filesystem/registry operations, not a cross-process transaction. Run one installer at a time. Ordinary failure attempts restore the previous installation and PATH; forced shutdown during replacement can leave a `.camel-backup-*` folder beside the destination for manual recovery. User libraries remain in their separate data directory.

Unattended installation: run the native setup executable with `--bundle <extracted-folder> --install-to <absolute-folder>`. PATH is enabled by default; `--no-path` skips it. Success returns a JSON installation receipt. Normal launches open the graphical wizard.

## Managed uninstall

The matching extracted setup bundle supports `--uninstall-from <absolute-folder>` and optional `--no-path`. The 0.3.1 installation receipt records managed files and Windows PATH ownership. Uninstall verifies both the bundle and every installed managed file before staging only those files into a sibling recovery directory; it does not recursively delete the installation or user-library directories. Unrelated files remain. Modified/missing files, legacy receipts, symlink/reparse paths and mismatched bundles fail closed. Run one setup/uninstall at a time. A stopped process can leave a recovery directory for manual restoration. The original bundle must remain outside the destination. Windows preserves raw PATH values and registry types (REG_SZ/REG_EXPAND_SZ), verifies the expected value before an update and checks readback. Windows removes an unambiguous owned PATH entry only; Unix and legacy/unowned entries are left for manual review.

## Checks

```powershell
cargo fmt --manifest-path installer/Cargo.toml --check
cargo clippy --manifest-path installer/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path installer/Cargo.toml --locked
```

The optional `capture` feature enables a screenshot of the real native renderer through `CAMEL_SETUP_CAPTURE_TO`; ordinary release builds exclude capture code. Tests use temporary directories and do not change the developer's actual PATH or install Camel for them.
