# Camel distributions

This directory is a **download index and historical reference**, not the source of truth for builds. Current code is maintained in the repository's top-level runtime, Studio, installer, packages, libraries, and examples.

## Official historical downloads

The following existing GitHub Release assets were inventoried on 2026-12-08. Their original URLs, asset IDs, sizes and published digests are retained in [ARCHIVE_INDEX.json](ARCHIVE_INDEX.json). They are old previews, not certification of the current source. The current production distribution target is Windows; prior Linux and macOS preview downloads remain available.

| Download | Release | SHA-256 reported by GitHub |
| --- | --- | --- |
| [Camel-v.0.3.0-windows-x86_64-studio-setup.zip](https://github.com/LuminaryLabs-Dev/Camel-Language/releases/download/Camel-Preview-3.0/Camel-v.0.3.0-windows-x86_64-studio-setup.zip) | [Camel-Preview-3.0](https://github.com/LuminaryLabs-Dev/Camel-Language/releases/tag/Camel-Preview-3.0) | `1eebf307540ac296aa60c9a5c699ff724ea5e5bca0bbadfb53dd19674b0009ec` |
| [Camel-0.2.0-preview-linux-x86_64-studio-logo-setup.zip](https://github.com/LuminaryLabs-Dev/Camel-Language/releases/download/Camel-Preview-2.0/Camel-0.2.0-preview-linux-x86_64-studio-logo-setup.zip) | [Camel-Preview-2.0](https://github.com/LuminaryLabs-Dev/Camel-Language/releases/tag/Camel-Preview-2.0) | `df0d3135f93d243e81226c684abd35fe56bcd7b49cad70c36116fc306388a6cc` |
| [Camel-0.2.0-preview-macos-aarch64-studio-logo-setup.zip](https://github.com/LuminaryLabs-Dev/Camel-Language/releases/download/Camel-Preview-2.0/Camel-0.2.0-preview-macos-aarch64-studio-logo-setup.zip) | [Camel-Preview-2.0](https://github.com/LuminaryLabs-Dev/Camel-Language/releases/tag/Camel-Preview-2.0) | `d9aa0141cf179c8f98ca2262fb88dca3a5ca5b866b33454716806d245d651d69` |
| [Camel-0.2.0-preview-windows-x86_64-studio-logo-setup.zip](https://github.com/LuminaryLabs-Dev/Camel-Language/releases/download/Camel-Preview-2.0/Camel-0.2.0-preview-windows-x86_64-studio-logo-setup.zip) | [Camel-Preview-2.0](https://github.com/LuminaryLabs-Dev/Camel-Language/releases/tag/Camel-Preview-2.0) | `de2a66eebbb94596bc9589e6b7f728c94f916579e7624b39330a2f65a192d8e8` |

## Current candidate artifacts

See the [distribution workflow](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/workflows/distribution.yml) and select a successful run for the desired source revision. Candidate archives are named with version, OS, architecture, optional Studio and the first twelve characters of the checked-out source revision. Each successful candidate artifact contains the setup ZIP, its SHA-256 sidecar and its candidate JSON manifest; separate build receipts are retained with CI evidence. These are finite-retention CI candidates, not automatically published releases.

Local packaging writes ignored output here by default. Never commit generated archives, extracted copies, backup executables or build caches. The two legacy recovery references below remain intact for historical use, not as supported examples or current builds.

## Preserved snapshot inventory

All original tracked snapshot files are preserved in the immutable [pre-cleanup Git revision](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist), including backup binaries that were never official releases. No history rewrite or release asset deletion is performed. The retained directory READMEs point at the original trees; external deep links using a mutable main-branch path to a removed file need to use the corresponding immutable historical path. Missing untracked binaries and ZIPs cannot be reconstructed from these source snapshots.

| Historical snapshot | Original files | Original bytes | Disposition |
| --- | ---: | ---: | --- |
| [Camel-0.2.0-preview-windows-x86_64-studio-channel-fix](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-0.2.0-preview-windows-x86_64-studio-channel-fix) | 89 | 3,145,336 | Historical Git tree; directory pointer retained |
| [Camel-0.2.0-preview-windows-x86_64-studio-gguf-results-visible](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-0.2.0-preview-windows-x86_64-studio-gguf-results-visible) | 91 | 24,021,352 | Historical Git tree; directory pointer retained |
| [Camel-0.2.0-preview-windows-x86_64-studio-hf-url-fix](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-0.2.0-preview-windows-x86_64-studio-hf-url-fix) | 90 | 3,198,159 | Historical Git tree; directory pointer retained |
| [Camel-0.2.0-preview-windows-x86_64-studio-logo-setup](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-0.2.0-preview-windows-x86_64-studio-logo-setup) | 69 | 2,850,709 | Historical Git tree; directory pointer retained |
| [Camel-0.2.0-preview-windows-x86_64-studio-runtime-controls](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-0.2.0-preview-windows-x86_64-studio-runtime-controls) | 90 | 3,210,499 | Historical Git tree; directory pointer retained |
| [Camel-0.2.0-preview](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-0.2.0-preview) | 32 | 268,967 | Historical Git tree; directory pointer retained |
| [Camel-Audio-Runtime](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-Audio-Runtime) | 7 | 47,630 | Recovery reference retained |
| [Camel-Trees-Demo](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-Trees-Demo) | 3 | 5,459 | Recovery reference retained |
| [Camel-v.0.3.0-windows-x86_64-studio-offline-updater-bootstrap-final](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-v.0.3.0-windows-x86_64-studio-offline-updater-bootstrap-final) | 98 | 3,398,666 | Historical Git tree; directory pointer retained |
| [Camel-v.0.3.0-windows-x86_64-studio-offline-updater-command](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-v.0.3.0-windows-x86_64-studio-offline-updater-command) | 98 | 3,397,461 | Historical Git tree; directory pointer retained |
| [Camel-v.0.3.0-windows-x86_64-studio-recursive-project-browser](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-v.0.3.0-windows-x86_64-studio-recursive-project-browser) | 98 | 3,392,997 | Historical Git tree; directory pointer retained |
| [Camel-v.0.3.0-windows-x86_64-studio-setup](https://github.com/LuminaryLabs-Dev/Camel-Language/tree/3cb1ac574041f5ed2206f19214cfd56000315242/Camel/dist/Camel-v.0.3.0-windows-x86_64-studio-setup) | 92 | 3,315,932 | Historical Git tree; directory pointer retained |

To recover a specific original directory without changing the current working tree:

```bash
git archive --format=zip --output=historical-source.zip 3cb1ac574041f5ed2206f19214cfd56000315242 Camel/dist/<snapshot-directory>
```

The Git archive contains only the original tracked files, not the full native installer ZIP. For installers use the release assets or verified CI artifacts above. A new release requires explicit certification and publication.
