use crate::Result;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(any(unix, test))]
const START: &str = "# >>> Camel PATH >>>";
#[cfg(any(unix, test))]
const END: &str = "# <<< Camel PATH <<<";

#[derive(Clone)]
struct Edit {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Vec<u8>,
}

#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
struct WindowsPath {
    value: String,
    kind: String,
}

pub struct Plan {
    files: Vec<Edit>,
    #[cfg(windows)]
    registry: Option<(Option<WindowsPath>, WindowsPath)>,
}

impl Plan {
    pub fn prepare(bin: &Path, enabled: bool) -> Result<Self> {
        if !enabled {
            return Ok(Self {
                files: Vec::new(),
                #[cfg(windows)]
                registry: None,
            });
        }
        #[cfg(windows)]
        {
            let before = windows_path(None)?;
            let value = add_windows_entry(
                before.as_ref().map_or("", |entry| entry.value.as_str()),
                &bin.to_string_lossy(),
            );
            let after = WindowsPath {
                value,
                kind: before
                    .as_ref()
                    .map_or_else(|| "String".into(), |entry| entry.kind.clone()),
            };
            Ok(Self {
                files: Vec::new(),
                registry: Some((before, after)),
            })
        }
        #[cfg(unix)]
        {
            let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set.")?);
            let zdir = std::env::var_os("ZDOTDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.clone());
            let config = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"));
            unix_plan(&home, &zdir, &config, bin)
        }
    }

    /// Only entries inserted by this installation are owned by it.
    pub fn added_windows_entry(&self) -> bool {
        #[cfg(windows)]
        {
            self.registry
                .as_ref()
                .is_some_and(|(before, after)| before.as_ref() != Some(after))
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn prepare_removal(bin: &Path, owned: bool) -> Result<Self> {
        #[cfg(windows)]
        {
            if owned {
                let before = windows_path(None)?;
                if let Some(entry) = &before {
                    if let Some(value) =
                        remove_owned_windows_entry(&entry.value, &bin.to_string_lossy())
                    {
                        let after = WindowsPath {
                            value,
                            kind: entry.kind.clone(),
                        };
                        return Ok(Self {
                            files: Vec::new(),
                            registry: Some((before, after)),
                        });
                    }
                }
            }
        }
        // Legacy, ambiguous and non-Windows entries are preserved for manual review.
        let _ = owned;
        Self::prepare(bin, false)
    }

    pub fn apply(&self) -> Result<()> {
        let mut changed = Vec::new();
        for edit in &self.files {
            if let Err(error) = write_atomic(&edit.path, &edit.after) {
                for previous in changed.into_iter().rev() {
                    restore(previous)?;
                }
                return Err(error);
            }
            changed.push(edit);
        }
        #[cfg(windows)]
        if let Some((before, after)) = &self.registry {
            // Compare against the raw registry snapshot even for a no-op. Never
            // restore a stale snapshot over another process's PATH changes.
            windows_path(Some((before.as_ref(), after)))?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn rollback(&self) -> Result<()> {
        for edit in self.files.iter().rev() {
            restore(edit)?;
        }
        Ok(())
    }

    pub fn locations(&self) -> Vec<String> {
        #[cfg(windows)]
        if self.registry.is_some() {
            return vec!["Windows user PATH".into()];
        }
        self.files
            .iter()
            .map(|e| e.path.display().to_string())
            .collect()
    }
}

#[cfg(any(unix, test))]
fn unix_plan(home: &Path, zdir: &Path, config: &Path, bin: &Path) -> Result<Plan> {
    let quoted = shell_quote(&bin.to_string_lossy());
    let block = format!("{START}\ncase \":${{PATH:-}}:\" in\n    *:{quoted}:*) ;;\n    *) export PATH={quoted}${{PATH:+:\"$PATH\"}} ;;\nesac\n{END}");
    let mut paths = vec![
        home.join(".profile"),
        home.join(".bashrc"),
        zdir.join(".zprofile"),
        zdir.join(".zshrc"),
    ];
    for name in [".bash_profile", ".bash_login"] {
        let path = home.join(name);
        if path.exists() {
            paths.push(path);
        }
    }
    let fish_path = config.join("fish/conf.d/camel.fish");
    let fish = format!(
        "{START}\nfish_add_path --global {}\n{END}",
        fish_quote(&bin.to_string_lossy())
    );
    paths.push(fish_path.clone());
    let mut files = Vec::new();
    for path in paths {
        let is_fish = path == fish_path;
        // Preserve dotfile symlinks by writing their existing target.
        let path = if path.exists() {
            path.canonicalize()?
        } else {
            path
        };
        if files.iter().any(|edit: &Edit| edit.path == path) {
            continue;
        }
        let before = if path.exists() {
            Some(fs::read(&path)?)
        } else {
            None
        };
        let source = std::str::from_utf8(before.as_deref().unwrap_or_default())?;
        let after = replace_block(source, if is_fish { &fish } else { &block })?.into_bytes();
        files.push(Edit {
            path,
            before,
            after,
        });
    }
    Ok(Plan {
        files,
        #[cfg(windows)]
        registry: None,
    })
}

#[cfg(any(unix, test))]
fn replace_block(source: &str, replacement: &str) -> Result<String> {
    let mut result = source.to_string();
    if let Some(start) = result.find(START) {
        let end = result[start..]
            .find(END)
            .ok_or("An existing Camel PATH block is incomplete. Repair it before installing.")?
            + start
            + END.len();
        if result[..start].contains(END)
            || result[end..].contains(START)
            || result[end..].contains(END)
        {
            return Err(
                "Multiple or incomplete Camel PATH blocks exist. Repair them before installing."
                    .into(),
            );
        }
        result.replace_range(start..end, replacement);
        return Ok(result);
    }
    if result.contains(END) {
        return Err("An existing Camel PATH block is incomplete.".into());
    }
    if !result.is_empty() && !result.ends_with('\n') {
        result.push('\n');
    }
    result.push_str(replacement);
    result.push('\n');
    Ok(result)
}

#[cfg(any(unix, test))]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
#[cfg(any(unix, test))]
fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

#[cfg(any(windows, test))]
fn add_windows_entry(current: &str, bin: &str) -> String {
    let normalize = normalize_windows_entry;
    if current
        .split(';')
        .any(|entry| normalize(entry) == normalize(bin))
    {
        return current.into();
    }
    if current.is_empty() {
        bin.into()
    } else {
        format!("{current};{bin}")
    }
}

#[cfg(any(windows, test))]
fn normalize_windows_entry(value: &str) -> String {
    value
        .trim()
        .trim_matches('"')
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_lowercase()
}

#[cfg(any(windows, test))]
fn remove_owned_windows_entry(current: &str, bin: &str) -> Option<String> {
    let entries: Vec<_> = current.split(';').collect();
    let matching: Vec<_> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| normalize_windows_entry(entry) == normalize_windows_entry(bin))
        .collect();
    // Do not remove a manually reformatted or ambiguous duplicate entry.
    if matching.len() != 1 || *matching[0].1 != bin {
        return None;
    }
    Some(
        entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| (index != matching[0].0).then_some(*entry))
            .collect::<Vec<_>>()
            .join(";"),
    )
}

#[cfg(windows)]
fn windows_path(
    change: Option<(Option<&WindowsPath>, &WindowsPath)>,
) -> Result<Option<WindowsPath>> {
    use std::{os::windows::process::CommandExt, process::Command};

    // Read the literal registry value and its type; the Environment API can
    // expand %variables% and change REG_EXPAND_SZ into REG_SZ on a rewrite.
    // Both expected and replacement snapshots travel through JSON environment
    // variables, never through interpolation into the PowerShell source.
    let script = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
if ($null -eq $key) { throw 'Windows user Environment registry key is missing.' }
try {
    function Read-UserPath {
        $value = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -eq $value) { return $null }
        $kind = $key.GetValueKind('Path').ToString()
        if ($kind -notin @('String', 'ExpandString') -or $value -isnot [string]) {
            throw 'Unsupported user PATH registry type.'
        }
        return @{ value = $value; kind = $kind }
    }
    function Same-Path($left, $right) {
        if ($null -eq $left -or $null -eq $right) {
            return ($null -eq $left -and $null -eq $right)
        }
        return ($left.kind -ceq $right.kind -and $left.value -ceq $right.value)
    }
    $current = Read-UserPath
    if ($env:CAMEL_SETUP_WRITE_PATH -eq '1') {
        $expected = ConvertFrom-Json -InputObject $env:CAMEL_SETUP_EXPECTED_PATH
        $next = ConvertFrom-Json -InputObject $env:CAMEL_SETUP_NEXT_PATH
        if (-not (Same-Path $current $expected)) {
            throw 'User PATH changed during setup; retry after other editors finish.'
        }
        if (-not (Same-Path $current $next)) {
            $kind = [Microsoft.Win32.RegistryValueKind]$next.kind
            $key.SetValue('Path', [string]$next.value, $kind)
            $current = Read-UserPath
            if (-not (Same-Path $current $next)) {
                throw 'User PATH readback did not match the intended value.'
            }
        }
    }
    ConvertTo-Json -InputObject $current -Compress
} finally {
    $key.Dispose()
}
"#;
    // Resolve PowerShell from the system directory rather than the user's PATH.
    let system_root = std::env::var_os("SystemRoot").ok_or("SystemRoot is not set.")?;
    let executable =
        PathBuf::from(system_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = Command::new(executable);
    command.creation_flags(0x08000000).args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]);
    command.env(
        "CAMEL_SETUP_WRITE_PATH",
        if change.is_some() { "1" } else { "0" },
    );
    if let Some((before, after)) = change {
        command.env("CAMEL_SETUP_EXPECTED_PATH", serde_json::to_string(&before)?);
        command.env("CAMEL_SETUP_NEXT_PATH", serde_json::to_string(after)?);
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(format!(
            "Windows PATH update failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let actual: Option<WindowsPath> = serde_json::from_slice(&output.stdout)?;
    if let Some((before, after)) = change {
        if actual.as_ref() != Some(after) {
            return Err("Windows user PATH readback mismatch.".into());
        }
        if before != Some(after) {
            notify_environment_changed();
        }
    }
    Ok(actual)
}

#[cfg(windows)]
fn notify_environment_changed() {
    // Broadcast the standard environment-change message for new shells.
    // The registry write is already verified; an unresponsive window must
    // not turn it into a failed transaction.
    use std::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        fn SendMessageTimeoutW(
            window: *mut c_void,
            message: u32,
            wparam: usize,
            lparam: isize,
            flags: u32,
            timeout: u32,
            result: *mut usize,
        ) -> isize;
    }
    let environment: Vec<u16> = "Environment\0".encode_utf16().collect();
    let mut result = 0;
    unsafe {
        SendMessageTimeoutW(
            0xffffusize as *mut c_void,
            0x001a,
            0,
            environment.as_ptr() as isize,
            0x0002,
            100,
            &mut result,
        );
    }
}

fn restore(edit: &Edit) -> Result<()> {
    match &edit.before {
        Some(bytes) => write_atomic(&edit.path, bytes),
        None => {
            if edit.path.exists() {
                fs::remove_file(&edit.path)?;
            }
            Ok(())
        }
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().ok_or("Missing file parent.")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    if path.exists() {
        file.as_file()
            .set_permissions(fs::metadata(path)?.permissions())?;
    }
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_path_preserves_existing_entries_and_does_not_duplicate() {
        let existing = "C:\\Tools;%USERPROFILE%\\bin;C:\\Camel\\bin\\";
        assert_eq!(add_windows_entry(existing, "c:\\camel\\bin"), existing);
        assert_eq!(
            add_windows_entry("C:\\Tools", "C:\\Camel\\bin"),
            "C:\\Tools;C:\\Camel\\bin"
        );
    }

    #[test]
    fn windows_path_round_trip_preserves_raw_separators_and_variables() {
        let original = r"%USERPROFILE%\bin;C:\Tools;;";
        let bin = r"C:\Camel\bin";
        let added = add_windows_entry(original, bin);
        assert_eq!(added, format!("{original};{bin}"));
        assert_eq!(
            remove_owned_windows_entry(&added, bin).as_deref(),
            Some(original)
        );
        assert_eq!(add_windows_entry(r"C:/Camel/bin", bin), r"C:/Camel/bin");
    }

    #[test]
    fn removal_preserves_unrelated_and_ambiguous_windows_path_entries() {
        let bin = r"C:\Camel\bin";
        assert_eq!(
            remove_owned_windows_entry(r"C:\Tools;C:\Camel\bin;%USERPROFILE%\bin", bin),
            Some(r"C:\Tools;%USERPROFILE%\bin".into())
        );
        assert_eq!(remove_owned_windows_entry(r"C:\Tools", bin), None);
        assert_eq!(remove_owned_windows_entry(r"c:\camel\bin", bin), None);
        assert_eq!(
            remove_owned_windows_entry(r"C:\Camel\bin;C:\Camel\bin\", bin),
            None
        );
    }

    #[test]
    fn unix_updates_are_repeatable_and_rollback_preserves_dotfiles() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let profile = home.join(".profile");
        let original = b"# my configuration\nexport EDITOR=vi\n";
        fs::write(&profile, original).unwrap();
        let bin = home.join("Camel's install/bin");
        let first = unix_plan(home, home, &home.join(".config"), &bin).unwrap();
        first.apply().unwrap();
        let first_contents = fs::read_to_string(&profile).unwrap();
        let second = unix_plan(home, home, &home.join(".config"), &bin).unwrap();
        second.apply().unwrap();
        let updated = fs::read_to_string(&profile).unwrap();
        assert_eq!(updated, first_contents);
        assert_eq!(updated.matches(START).count(), 1);
        assert!(updated.contains("export EDITOR=vi"));
        first.rollback().unwrap();
        assert_eq!(fs::read(&profile).unwrap(), original);
        assert!(!home.join(".bashrc").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_real_shell_loads_a_quoted_path_once() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let bin = home.join("Camel's folder/bin");
        let plan = unix_plan(home, home, &home.join(".config"), &bin).unwrap();
        plan.apply().unwrap();
        let output = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                ". \"$1\"; . \"$1\"; printf '%s' \"$PATH\"",
                "camel-path-test",
            ])
            .arg(home.join(".profile"))
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{}:/usr/bin:/bin", bin.display())
        );
    }
}
