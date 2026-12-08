# Install Camel

Obtain the Camel setup ZIP built for your operating system and CPU architecture from the [distribution download index](../Camel/dist/README.md), and extract the **entire archive** before starting setup. Official historical release assets retain their URLs; current candidate ZIPs are published only as successful, revision-specific CI artifacts until release certification. Historical Linux and macOS preview assets do not establish current platform support.

## Start the graphical wizard

| Platform | Start setup | Default installation folder |
| --- | --- | --- |
| Windows | Double-click `Camel-Setup.exe`. | `%LOCALAPPDATA%\Programs\Camel` |
| macOS | Open `Install-Camel.command`, or run `sh Install-Camel.command`. | `~/Library/Application Support/Camel` |
| Linux | Run `sh install.sh`; it opens the native setup window. | `${XDG_DATA_HOME:-~/.local/share}/camel` |

Choose the installation folder, keep **Add Camel commands to my PATH** selected, review the choices, and click **Install Camel**. This installs for the current account. The default folder and user PATH do not require administrator access. Studio is installed when included in the bundle.

Open a new terminal after setup and run:

```text
camel --version
```

To update an existing installation from a local package, extract the full Camel distribution ZIP and open a terminal in that folder. Run `camel --update` if this version is installed, or `./bin/camel --update` (`.\bin\camel.exe --update` on Windows) to bootstrap the command from the extracted bundle. The bundled CLI finds the installed Camel folder through PATH, then opens setup with that folder selected. No network connection is used. Close Camel Studio before installing.

If the terminal was launched from an application that already had an old environment, restart that application or sign out and back in. Setup cannot rewrite the environment of terminals that are already running.

The wizard updates Windows user PATH. On macOS/Linux it adds marked PATH blocks to `.profile`, `.bashrc`, existing `.bash_profile`/`.bash_login`, and zsh `.zprofile`/`.zshrc` (respecting `ZDOTDIR`), plus a fish snippet (respecting `XDG_CONFIG_HOME`). Repeated setup replaces the block rather than duplicating it. Custom shells or dotfiles that later overwrite PATH may need to include `<installation>/bin` themselves.

PATH makes `camel`, `camel-audio-runtime`, and optional `camel-studio` available by command name.

## Upgrades and portable use

Run setup from a newly extracted archive and choose the existing installation folder to upgrade. Close running Camel or Studio processes first. The wizard checks the distribution and stages the new files before replacement. It identifies installations by `INSTALLATION.json` and refuses to replace unrelated folders. Store personal scripts/output outside the program installation folder; program files are replaced on upgrade. Library data stays in its separate user data location.

Uncheck the PATH option to install without changing the account environment. The extracted `bin/camel` or `bin/camel.exe` also works directly without installation.

## Managed uninstall (0.3.1 candidate)

Close Camel and Studio. Extract the matching verified setup bundle outside the installation, then run its setup executable with an explicit absolute target:

```powershell
$setup = (Resolve-Path .\Camel-Setup.exe).Path
$bundle = (Get-Location).Path
$target = Join-Path $env:LOCALAPPDATA 'Programs/Camel'
Start-Process -FilePath $setup -ArgumentList @('--bundle', ('"' + $bundle + '"'), '--uninstall-from', ('"' + $target + '"')) -Wait
```

This removes only the receipt's checksum-verified managed files. Unrelated files and external user data remain. If managed files are modified/missing or the receipt/bundle does not match, uninstall refuses without removing files. Upgrade older installs first. Windows preserves the raw user PATH registry type, unexpanded variables and existing separators, and removes only the exact installer-owned user PATH entry; `--no-path` leaves PATH alone. Pre-existing/ambiguous/legacy entries and Unix shell PATH blocks are preserved for manual cleanup. Interrupted removals can leave a sibling `.camel-uninstall-*` recovery folder containing staged managed files; restore it before retrying. The setup executable is run from the matching extracted bundle, not from the installed program.

## Platform requirements

Each OS needs matching native binaries. The graphical wizard uses OpenGL and needs a desktop display; headless machines can use the unattended options in the [installer guide](../installer/README.md). Linux runtime builds use ALSA, and the GUI needs desktop/OpenGL libraries. macOS application signing/notarization and Windows code signing are not configured in this preview; follow the OS controls for software from a trusted source.

## Build a distribution

Verified candidate builds require a clean, full-history Git checkout, rustup with the pinned `rust-toolchain.toml`, PowerShell 7 and Python 3.11+. In the same PowerShell session, first run `./scripts/set-build-context.ps1 -InstallToolchain` to set the exact source revision. Build the runtime and installer in release mode using `--locked`, plus Studio if needed, then run `./scripts/package-preview.ps1 [-IncludeStudio] [-Target <native Rust triple>]`.

The packager rejects stale binaries, inconsistent Cargo versions, wrong targets and changed source digests. It includes `BUILD_RECEIPT.json` with source revision, actual compiler, native target, dependency-lock hashes, pinned source digests and per-executable identities/hashes, alongside the installer and bundle manifests. Receipts are not signatures or proof of byte-identical native rebuilds. A plain development build reports an unknown source revision unless explicitly bound to a clean checkout. Native packaging is necessary for inspecting each executable; cross-target packaging is not certified here. The current distribution acceptance target is Windows, while runtime/source verification extends to Linux. CI does not publish releases automatically.

The default local filename includes the source commit prefix and is ignored by Git. CI additionally seals the archive with a `.sha256` sidecar and a `.json` candidate manifest, verifies exact ZIP member coverage and installed payloads, and uploads the archive only after successful installation and upgrade tests. Candidate ZIPs are retained for 30 days and separate evidence for 90 days, subject to repository retention limits. Never overwrite an older asset or add extracted preview copies to source control.

Platform behavior follows [Windows user environment variables](https://learn.microsoft.com/en-us/dotnet/api/system.environment.setenvironmentvariable), [Bash startup files](https://www.gnu.org/software/bash/manual/html_node/Bash-Startup-Files), [zsh startup files](https://zsh.sourceforge.io/Doc/Release/Files.html), and [fish PATH configuration](https://fishshell.com/docs/current/tutorial.html).
