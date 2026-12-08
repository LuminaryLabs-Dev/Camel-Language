//! Uninstall only verified installer-owned files from a matching extracted bundle.
use crate::{
    bundle::{hash, safe_relative, Bundle},
    install::Receipt,
    path::Plan,
    Result,
};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallReceipt {
    pub destination: PathBuf,
    pub removed_files: usize,
    pub already_absent: bool,
    pub preserved_unowned_files: bool,
    pub path_locations_removed: Vec<String>,
    pub path_locations_preserved: Vec<String>,
    pub recovery_directory: Option<PathBuf>,
}

fn plain(path: &Path, directory: bool) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(format!("Refusing reparse point: {}", path.display()).into());
        }
    }
    if metadata.file_type().is_symlink()
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err(format!("Unexpected file type: {}", path.display()).into());
    }
    Ok(())
}

fn checked_file(root: &Path, relative: &str) -> Result<PathBuf> {
    if !safe_relative(relative) {
        return Err(format!("Unsafe managed path: {relative}").into());
    }
    let mut current = root.to_path_buf();
    let parts: Vec<_> = Path::new(relative).components().collect();
    for (index, part) in parts.iter().enumerate() {
        current.push(part.as_os_str());
        plain(&current, index + 1 != parts.len())?;
    }
    Ok(current)
}

fn validate_receipt(bundle: &Bundle, destination: &Path) -> Result<Receipt> {
    let receipt: Receipt =
        serde_json::from_slice(&fs::read(checked_file(destination, "INSTALLATION.json")?)?)?;
    if receipt.product != "Camel"
        || receipt.destination != destination
        || receipt.version != bundle.manifest.version
        || receipt.managed_files.is_empty()
        || receipt.managed_files != bundle.manifest.files
    {
        return Err("Use the matching verified bundle for this installation. Older installs need an upgrade before managed uninstall.".into());
    }
    let mut names = BTreeSet::new();
    for file in &receipt.managed_files {
        if file.path.eq_ignore_ascii_case("INSTALLATION.json")
            || !names.insert(file.path.to_lowercase())
        {
            return Err("Invalid managed file inventory.".into());
        }
        let path = checked_file(destination, &file.path)?;
        if hash(&path)? != file.sha256.to_lowercase() {
            return Err(format!(
                "Managed file changed: {}. Back up your changes before uninstalling.",
                file.path
            )
            .into());
        }
    }
    Ok(receipt)
}

pub fn uninstall(bundle: &Bundle, requested: &Path, remove_path: bool) -> Result<UninstallReceipt> {
    if !requested.is_absolute()
        || requested.file_name().is_none()
        || requested
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err("Specify an absolute installation directory without traversal.".into());
    }
    bundle.verify()?;
    if !requested.try_exists()? {
        return Ok(UninstallReceipt {
            destination: requested.to_path_buf(),
            removed_files: 0,
            already_absent: true,
            preserved_unowned_files: false,
            path_locations_removed: Vec::new(),
            path_locations_preserved: Vec::new(),
            recovery_directory: None,
        });
    }
    plain(requested, true)?;
    let destination = crate::canonicalize(requested)?;
    if destination.starts_with(&bundle.root) || bundle.root.starts_with(&destination) {
        return Err("The installer bundle and target must be separate directories.".into());
    }
    let receipt = validate_receipt(bundle, &destination)?;
    let plan = Plan::prepare_removal(
        &destination.join("bin"),
        remove_path && receipt.windows_path_owned,
    )?;
    let removed_locations = plan.locations();
    let preserved_locations = receipt
        .path_locations
        .iter()
        .filter(|location| !removed_locations.contains(location))
        .cloned()
        .collect();
    let parent = destination.parent().ok_or("Missing installation parent.")?;
    // Keep the quarantine on disk even if the process stops unexpectedly.
    let quarantine = tempfile::Builder::new()
        .prefix(".camel-uninstall-")
        .tempdir_in(parent)?
        .keep();
    let mut moved = Vec::new();
    let mut directories = BTreeSet::new();
    let result = (|| -> Result<()> {
        for file in &receipt.managed_files {
            let source = checked_file(&destination, &file.path)?;
            if hash(&source)? != file.sha256.to_lowercase() {
                return Err(format!("Managed file changed: {}", file.path).into());
            }
            let target = quarantine.join(&file.path);
            fs::create_dir_all(target.parent().ok_or("Missing quarantine parent.")?)?;
            fs::rename(&source, &target)?;
            moved.push(file.path.clone());
            let mut directory = source.parent();
            while let Some(path) = directory {
                if path == destination {
                    break;
                }
                directories.insert(path.to_path_buf());
                directory = path.parent();
            }
        }
        fs::rename(
            checked_file(&destination, "INSTALLATION.json")?,
            quarantine.join("INSTALLATION.json"),
        )?;
        moved.push("INSTALLATION.json".into());
        plan.apply()?;
        Ok(())
    })();
    if let Err(error) = result {
        for relative in moved.iter().rev() {
            let target = destination.join(relative);
            if target.exists() || fs::rename(quarantine.join(relative), &target).is_err() {
                return Err(format!(
                    "Uninstall failed: {error}. Restore staged files from {}.",
                    quarantine.display()
                )
                .into());
            }
        }
        let _ = fs::remove_dir_all(&quarantine);
        return Err(error);
    }
    let mut directories: Vec<_> = directories.into_iter().collect();
    directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for directory in directories {
        // remove_dir never removes unrelated files, links or nonempty directories.
        let _ = fs::remove_dir(directory);
    }
    let _ = fs::remove_dir(&destination);
    let recovery_directory = if fs::remove_dir_all(&quarantine).is_ok() {
        None
    } else {
        Some(quarantine)
    };
    Ok(UninstallReceipt {
        preserved_unowned_files: destination.exists(),
        destination,
        removed_files: receipt.managed_files.len(),
        already_absent: false,
        path_locations_removed: removed_locations,
        path_locations_preserved: preserved_locations,
        recovery_directory,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::{File, Manifest};

    fn fixture(root: &Path) -> (Bundle, PathBuf) {
        let source = root.join("bundle");
        let destination = root.join("installed");
        for path in [&source, &destination] {
            fs::create_dir_all(path.join("bin")).unwrap();
            fs::write(path.join("bin/camel"), b"program").unwrap();
        }
        let source = crate::canonicalize(&source).unwrap();
        let destination = crate::canonicalize(&destination).unwrap();
        let file = File {
            path: "bin/camel".into(),
            sha256: hash(&source.join("bin/camel")).unwrap(),
        };
        let receipt = Receipt {
            product: "Camel".into(),
            version: "v.test".into(),
            destination: destination.clone(),
            path_locations: Vec::new(),
            managed_files: vec![file.clone()],
            windows_path_owned: false,
        };
        fs::write(
            destination.join("INSTALLATION.json"),
            serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
        let bundle = Bundle {
            root: source,
            manifest: Manifest {
                format_version: 1,
                version: receipt.version,
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                files: vec![file],
            },
        };
        (bundle, destination)
    }

    #[test]
    fn removes_only_owned_files_and_preserves_unrelated_content() {
        let temporary = tempfile::tempdir().unwrap();
        let (bundle, destination) = fixture(temporary.path());
        fs::write(destination.join("bin/personal.txt"), b"keep").unwrap();
        let result = uninstall(&bundle, &destination, false).unwrap();
        assert_eq!(result.removed_files, 1);
        assert!(result.preserved_unowned_files);
        assert!(result.recovery_directory.is_none());
        assert!(!destination.join("bin/camel").exists());
        assert_eq!(
            fs::read(destination.join("bin/personal.txt")).unwrap(),
            b"keep"
        );
        assert!(uninstall(&bundle, &destination, false).is_err());
    }

    #[test]
    fn refuses_modified_managed_file_before_any_removal() {
        let temporary = tempfile::tempdir().unwrap();
        let (bundle, destination) = fixture(temporary.path());
        fs::write(destination.join("bin/camel"), b"modified").unwrap();
        assert!(uninstall(&bundle, &destination, false).is_err());
        assert!(destination.join("INSTALLATION.json").is_file());
        assert_eq!(
            fs::read(destination.join("bin/camel")).unwrap(),
            b"modified"
        );
    }

    #[test]
    fn clean_uninstall_is_repeatable() {
        let temporary = tempfile::tempdir().unwrap();
        let (bundle, destination) = fixture(temporary.path());
        let result = uninstall(&bundle, &destination, false).unwrap();
        assert!(!result.preserved_unowned_files);
        assert!(!destination.exists());
        assert!(
            uninstall(&bundle, &destination, false)
                .unwrap()
                .already_absent
        );
    }

    #[test]
    fn refuses_wrong_bundle_and_unrelated_folder() {
        let temporary = tempfile::tempdir().unwrap();
        let (mut bundle, destination) = fixture(temporary.path());
        bundle.manifest.version = "wrong".into();
        assert!(uninstall(&bundle, &destination, false).is_err());
        let unrelated = destination.parent().unwrap().join("personal");
        fs::create_dir(&unrelated).unwrap();
        fs::write(unrelated.join("important"), b"keep").unwrap();
        assert!(uninstall(&bundle, &unrelated, false).is_err());
        assert!(unrelated.join("important").is_file());
    }
}
