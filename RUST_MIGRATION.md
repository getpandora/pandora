# Rust migration

Pandora is being migrated to a native, cross-platform Rust application manager. The Rust executable does not invoke PowerShell scripts.

## Native Rust commands

The Rust implementation provides `help`, `version`, `init`, `validate`, `config`, `list`, `prefix`, `repo`, `cat`, `depends`, `search`, `check`, manifest-aware `download`, `cleanup`, `uninstall`, `cache [show]`, and `self`. `init` writes missing root/cache configuration values, installs the running executable under `apps/pandora`, links `current` and `bin`, and registers `bin` on PATH. `validate <manifest>` checks a standalone local manifest against the Draft 7 schema and the template rules. Download supports `download *`, HTTP(S), cached artifacts, SHA-256/SHA-512 verification from the manifest's `checksum` file, and transfer progress.

`install` and `update` first check every app (manifest, URLs, hashes, installed state, platform) without downloading, then use a bounded download queue and a sequential install queue. Defaults are three parallel downloads and a stop limit of three failures; configure them with `download-concurrency` (1-64) and `install-failure-limit` (1-1000). `update` uses the repository recorded in each app's `install.json`. `update *` (or `update` with no apps) runs `pandora self update` first; `-c/--cleanup` removes old versions of the updated apps afterwards and `-C/--rm-cache` removes their cached downloads (this replaces `cache rm`). `check [app...]` runs `pandora self check` first, then lists installed apps with newer repository versions. The manifest model (`repos::manifest`) resolves the download for the current platform and architecture. `apps::install::do_install` is the install transaction: extraction (`apps::extract`), scripts, `install.json`/`manifest.json`, the `current` switch and aliases (`apps::aliases`), with a rollback on failure. Linux and macOS installs are still refused until the transaction is tested there.

### Pandora itself

Pandora is never handled as a regular app: `*` selections skip it, and `install`/`update`/`uninstall pandora` point to the `self` commands.

| Command | Purpose |
| --- | --- |
| `pandora self config [name] [value]` | Pandora's own settings, stored as `self-<name>` (for example `update-repository`). |
| `pandora self update` | Update from the configured GitHub release repository. |
| `pandora self check` | Report whether a newer release exists. |
| `pandora self uninstall [-y]` | Remove the `bin` link, PATH entry and `apps/pandora`; apps, repositories, cache and configuration are kept. |

### Links

`current` version directories are NTFS junctions on Windows (no administrator rights or Developer Mode needed) and symbolic links on Unix. `bin` entries are symbolic links; on Windows, when the account may not create symbolic links, they fall back to hard links.

### Manifest scripts

The manifest `scripts` hooks `pre_install`, `install`, `post_install`, `pre_uninstall`, `uninstall`, and `post_uninstall` run only while Pandora runs them, with the platform shell: `cmd.exe` on Windows (use `%dir%`-style variables), `/bin/bash` on Linux and `/bin/zsh` on macOS (both use `$dir`-style variables). PowerShell is never used. Scripts receive `app`, `version`, `repo`, `dir`, `original_dir`, `persist_dir`, `global`, `pandoradir`, `cachedir`, and `architecture` as environment variables. Install scripts run during the install transaction, and a failing one rolls the install back. The manifest's `notes` are printed after the install queue.

```console
pandora config download-concurrency 3
pandora config install-failure-limit 3
pandora self config update-repository OWNER/REPOSITORY
```

### Logging

Diagnostics go through `tracing`: colored on the console (stderr) and, when `log-file` is set, as plain text with timestamps in a file. All settings use the `log-` prefix:

| Key | Values | Default |
| --- | --- | --- |
| `log-level` | `off`, `error`, `warn`, `info`, `debug`, `trace`, or a filter such as `info,pandora::apps=debug` | `info` |
| `log-color` | `auto`, `always`, `never` (`auto` honors `NO_COLOR` and non-terminal output) | `auto` |
| `log-file` | file path; relative paths are under the Pandora root | unset (no file) |
| `log-file-level` | same values as `log-level` | `debug` |
| `log-rotation` | `never`, `minutely`, `hourly`, `daily` | `never` |

`PANDORA_LOG` overrides `log-level`, and `--debug` raises the console to `debug`.

```console
pandora config log-file logs/pandora.log
pandora config log-level warn
```

Build and run the native frontend:

```console
cargo run -- --help
cargo run -- init --dry-run
cargo run -- config
cargo run -- list
cargo run -- validate path/to/manifest.json
```

The user data directory defaults to `%USERPROFILE%\.pandora` on Windows and `$HOME/.pandora` on Linux and macOS. `init` puts its `bin` folder at the end of the user's own PATH: on Windows in the user environment (`HKCU\Environment`, written as `%USERPROFILE%\.pandora\bin` through `windows-env`), and on Linux and macOS with a block in `~/.profile` (Linux) or `~/.zprofile` (macOS, zsh) that adds `$HOME/.pandora/bin` while that folder exists. `pandora self uninstall` removes either again. `PANDORA` overrides the user data directory, `PANDORA_GLOBAL` selects a global directory, and `PANDORA_CONFIG` overrides the JSON configuration file path.

## Rust dependencies

The current frontend uses Tokio for asynchronous filesystem and process operations, Reqwest with Rustls for HTTP input, Clap derive enums and argument structs for typed command parsing, Serde and Serde JSON for configuration and manifests, Regex for input validation, Validator for typed configuration checks, JSONSchema for Draft 7 manifest validation, and `self_update` for configured GitHub release updates. Manifest validation is part of the main `pandora` executable and uses the schema embedded from this project's `schema.json`.

| Area | Crate | Role |
| --- | --- | --- |
| JSON data | [`serde`](https://docs.rs/serde/latest/serde/) and [`serde_json`](https://docs.rs/serde_json/latest/serde_json/) | Configuration and local manifest data. |
| Async runtime | [`tokio`](https://docs.rs/tokio/latest/tokio/) | Async filesystem operations and native Git subprocess calls. |
| HTTP client | [`reqwest`](https://docs.rs/reqwest/latest/reqwest/) | Fetch remote schema and manifest inputs with Rustls TLS. |
| Progress display | [`indicatif`](https://docs.rs/indicatif/latest/indicatif/) | Show download progress when the server reports a length, with a spinner fallback. |
| CLI parsing | [`clap`](https://docs.rs/clap/latest/clap/) | Derive the command tree and typed per-command arguments. |
| Enum formatting | [`strum`](https://docs.rs/strum/latest/strum/) | Derive lowercase display names for command variants. |
| Hashing | [`sha2`](https://docs.rs/sha2/latest/sha2/) | Verify downloaded artifacts against SHA-256 or SHA-512 manifest hashes. |
| Regular expressions | [`regex`](https://docs.rs/regex/latest/regex/) | Validate configuration keys and app names. |
| Struct validation | [`validator`](https://docs.rs/validator/latest/validator/) | Apply typed constraints to configuration values. |
| JSON Schema | [`jsonschema`](https://docs.rs/jsonschema/latest/jsonschema/) | Validate Pandora manifests against the repository's Draft 7 schema. |
| Logging | [`tracing`](https://docs.rs/tracing/latest/tracing/), [`tracing-subscriber`](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/) and [`tracing-appender`](https://docs.rs/tracing-appender/latest/tracing_appender/) | Colored console and plain-text, optionally rotated log file, configured by `log-*` keys. |
| Self-update | [`self_update`](https://docs.rs/self_update/latest/self_update/) | Update the native executable from a configured GitHub release repository. |
| Windows APIs | [`windows`](https://docs.rs/windows/latest/windows/) | Target-specific dependency for native Windows integration as it is ported. |
| Unix APIs | [`nix`](https://docs.rs/nix/latest/nix/) | Target-specific dependency for native Unix integration as it is ported. |

`validator` handles Rust struct fields and does not replace arbitrary JSON Schema validation; manifest validation uses `jsonschema` directly.

## Migration order

1. Port shared configuration, filesystem paths, command metadata, and manifest validation.
2. Port repository management, dependency resolution, downloads, hashing, caching, and archive extraction.
3. Port install/uninstall state, shims, and platform-specific environment integration.
4. Port the remaining commands and replace the PowerShell-based packaging and CI workflows.

Existing PowerShell files are not part of the Rust runtime. They remain in the repository until their behavior and supporting workflows have native replacements.
