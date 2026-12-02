//! Self-hosting: `a4 self install|update|uninstall`, `a4 upgrade`, the
//! install receipt and the update nudge.
//!
//! Module map:
//!
//! * [`install`]   – `a4 self install` (verify, copy, receipt, PATH, output)
//! * [`uninstall`] – `a4 self uninstall`
//! * [`update`]    – `a4 self update` / `a4 upgrade`
//! * [`nudge`]     – throttled "a4 X is available" hint after other commands
//! * [`verify`]    – minisign + sha256 checks (key injected for tests)
//! * [`manifest`]  – `manifest.json` schema and release download helpers
//! * [`path_edit`] – rc-file / Windows user PATH edits and their removal
//! * [`receipt`]   – `~/.arete/receipt.json`
//! * [`latest`]    – `latest.json` pointer
//! * [`platform`]  – platform keys, asset names, URLs, PATH scanning
//! * [`keys`]      – the embedded release public key
//!
//! Shared helpers for the three commands (atomic binary copy, same-file
//! test, final stdout lines) live at the bottom of this file.

#![allow(dead_code)]

pub mod install;
pub mod keys;
pub mod latest;
pub mod manifest;
pub mod nudge;
pub mod path_edit;
pub mod platform;
pub mod receipt;
pub mod uninstall;
pub mod update;
pub mod verify;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub enum SelfCommands {
    /// Finish installing this binary into the install dir and write the receipt
    Install(InstallArgs),

    /// Download, verify and install a newer (or explicitly chosen) release
    Update(UpdateArgs),

    /// Remove the installed binary, receipt and PATH edits
    Uninstall(UninstallArgs),
}

#[derive(Args, Debug, Clone)]
pub struct InstallArgs {
    /// Install directory (default: $A4_INSTALL_DIR, $XDG_BIN_HOME, ~/.local/bin)
    #[arg(long, value_name = "DIR")]
    pub install_dir: Option<PathBuf>,

    /// Do not edit shell rc files / the Windows registry PATH
    #[arg(long)]
    pub no_modify_path: bool,

    /// How this binary was obtained: sh, ps1, npm or manual
    #[arg(long, value_name = "SOURCE", default_value = "manual")]
    pub source: String,

    /// checksums.txt downloaded with this binary (verified with --signature)
    #[arg(long, value_name = "FILE", requires = "signature")]
    pub checksums: Option<PathBuf>,

    /// checksums.txt.minisig for --checksums
    #[arg(long, value_name = "FILE", requires = "checksums")]
    pub signature: Option<PathBuf>,

    /// Overwrite an existing binary even if it is newer
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Debug, Clone)]
pub struct UpdateArgs {
    /// Target version (default: latest); downgrades are allowed when explicit
    pub version: Option<String>,

    /// Only report whether an update is available (exit 10 when it is)
    #[arg(long)]
    pub check: bool,

    /// Download and verify, then print the plan without replacing the binary
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug, Clone)]
pub struct UninstallArgs {}

/// Dispatch for `a4 self <cmd>` and `a4 upgrade`.
pub fn run(command: SelfCommands, json: bool) -> Result<()> {
    match command {
        SelfCommands::Install(args) => install::run(args, json),
        SelfCommands::Update(args) => update::run(args, json),
        SelfCommands::Uninstall(args) => uninstall::run(args, json),
    }
}

/// Once-per-24h "a4 X is available" hint on stderr. Called from `main()`
/// after the command ran and before telemetry is flushed. Never fails, never
/// prints when `--json`, `CI`, `A4_NO_UPDATE_CHECK` or a non-TTY stderr.
pub fn maybe_nudge(command_name: &str, json: bool) {
    nudge::maybe_nudge(command_name, json);
}

// ============================================================================
// Shared helpers
// ============================================================================

/// The running CLI version.
pub(crate) fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// RFC 3339 UTC timestamp with second precision and a `Z` suffix.
pub(crate) fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// `$HOME` (`%USERPROFILE%`).
pub(crate) fn home_dir() -> Result<PathBuf> {
    dirs::home_dir().ok_or_else(|| anyhow!("Could not find home directory"))
}

/// Basename of `$SHELL` (`zsh`, `bash`, `fish`), if set.
pub(crate) fn shell_basename() -> Option<String> {
    let shell = std::env::var_os("SHELL")?;
    Path::new(&shell)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
}

/// Whether PATH edits are disabled by the environment (`A4_NO_MODIFY_PATH=1`
/// or `CI`), independent of `--no-modify-path`.
pub(crate) fn path_edits_disabled() -> bool {
    std::env::var_os("A4_NO_MODIFY_PATH").is_some_and(|v| !v.is_empty())
        || std::env::var_os("CI").is_some()
}

/// Make a path absolute against the current directory (no symlink resolution).
pub(crate) fn absolute(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = std::env::current_dir().context("Failed to read the current directory")?;
    Ok(cwd.join(path))
}

/// Whether two paths name the same file (device + inode on Unix; canonical
/// path elsewhere). False when either does not exist.
#[cfg(unix)]
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Copy `src` to `target` via `a4.tmp-<pid>` in the same directory and an
/// atomic rename. On Windows, when the target is a running executable the
/// rename fails, so the old file is renamed aside (`a4.old-<pid>.exe`, which
/// Windows allows for running images) and removed once it is no longer busy.
pub(crate) fn install_binary(src: &Path, target: &Path) -> Result<()> {
    let dir = target
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent directory", target.display()))?;
    let pid = std::process::id();
    let tmp = dir.join(format!("a4.tmp-{pid}"));
    fs::copy(src, &tmp)
        .with_context(|| format!("Failed to copy {} to {}", src.display(), tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("Failed to chmod {}", tmp.display()))?;
    }
    match fs::rename(&tmp, target) {
        Ok(()) => Ok(()),
        Err(error) => {
            #[cfg(windows)]
            {
                if target.exists() {
                    let aside = dir.join(format!("a4.old-{pid}.exe"));
                    if fs::rename(target, &aside).is_ok() {
                        if fs::rename(&tmp, target).is_ok() {
                            if fs::remove_file(&aside).is_err() {
                                // Still running: let self-replace schedule the delete.
                                let _ = self_replace::self_delete_at(&aside);
                            }
                            return Ok(());
                        }
                        // Put the working binary back so a failed swap never
                        // leaves `a4.exe` missing. If even that fails, keep
                        // both files and tell the user where they are rather
                        // than deleting the only complete binaries we have.
                        if let Err(restore_error) = fs::rename(&aside, target) {
                            return Err(anyhow!(
                                "Failed to replace {target} ({error}) and could not restore the previous binary ({restore_error}). \
                                 Previous binary: {aside}. New binary: {tmp}. Move one of them to {target} by hand.",
                                target = target.display(),
                                aside = aside.display(),
                                tmp = tmp.display(),
                            ));
                        }
                    }
                }
            }
            let _ = fs::remove_file(&tmp);
            Err(error).with_context(|| format!("Failed to move {} into place", target.display()))
        }
    }
}

/// The removal command for a shadowing `a4` (never executed, only printed),
/// or `None` when no command is known to remove exactly that file.
///
/// A copy that `cargo install` put in `<root>/bin` (its metadata in `<root>`
/// lists `a4-cli`) gets `cargo uninstall --root <root> --bin a4 a4-cli`.
/// The command is pinned to that root because without `--root`, Cargo picks
/// the root from `CARGO_INSTALL_ROOT`, `install.root` or `CARGO_HOME`, which
/// can hold a different copy, such as the recorded install. Other Cargo
/// copies get no command. `npm uninstall -g` acts on npm's global prefix,
/// which is not known here, so npm copies get no command either.
pub(crate) fn removal_command(other: &Path) -> Option<String> {
    let text = other.to_str()?;
    if let Some(root) = cargo_install_root(other) {
        let root = shell_literal(root.to_str()?)?;
        Some(format!("cargo uninstall --root {root} --bin a4 a4-cli"))
    } else if text.contains(".cargo")
        || text.contains("node_modules")
        || text.contains("npm")
        || text.contains(".nvm")
    {
        None
    } else if cfg!(windows) {
        Some(format!("Remove-Item -LiteralPath {}", shell_literal(text)?))
    } else {
        Some(format!("rm -- {}", shell_literal(text)?))
    }
}

/// `text` as one literal word for the shell the hint is pasted into
/// (PowerShell on Windows, a POSIX shell or fish elsewhere), so `$`,
/// backticks, quotes and spaces in a path are not expanded or split. `None`
/// when it has control characters, which a pasted line cannot carry safely,
/// or, outside Windows, a backslash: fish reads `\\` and `\'` inside single
/// quotes as escapes, so no single-quoted form means the same path in every
/// supported shell.
fn shell_literal(text: &str) -> Option<String> {
    if text.chars().any(char::is_control) || (!cfg!(windows) && text.contains('\\')) {
        return None;
    }
    Some(if cfg!(windows) {
        // PowerShell single-quoted strings are literal; `'` (and its
        // typographic forms, which PowerShell also accepts) is doubled.
        let mut quoted = String::from("'");
        for c in text.chars() {
            if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
                quoted.push(c);
            }
            quoted.push(c);
        }
        quoted.push('\'');
        quoted
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    })
}

/// The Cargo install root that holds `binary` as `a4-cli`'s binary: its
/// directory is `<root>/bin` and `<root>/.crates2.json` or `.crates.toml`
/// records `a4-cli`.
fn cargo_install_root(binary: &Path) -> Option<PathBuf> {
    let bin = binary.parent()?;
    if bin.file_name()? != "bin" || binary.file_name()? != platform::binary_file_name() {
        return None;
    }
    let root = absolute(bin.parent()?).ok()?;
    [".crates2.json", ".crates.toml"]
        .iter()
        .any(|file| fs::read_to_string(root.join(file)).is_ok_and(|text| text.contains("a4-cli")))
        .then_some(root)
}

/// The two stdout lines every install prints last, even with `--json`.
/// Agents parse `A4_BIN=`; the export line makes the binary usable in the
/// current shell, whose PATH was snapshotted before any rc edit.
pub(crate) fn print_final_lines(binary: &Path, install_dir: &Path, home: &Path) {
    println!("A4_BIN={}", binary.display());
    if cfg!(windows) {
        println!("{}", path_edit::powershell_line(install_dir, home));
    } else {
        println!(
            "{}",
            path_edit::posix_export_line(&path_edit::shell_dir(install_dir, home))
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_binary_copies_atomically_and_is_executable() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::write(&src, "#!/bin/sh\necho hi\n").unwrap();
        let target = dir.path().join("bin").join(platform::binary_file_name());
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        install_binary(&src, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), fs::read(&src).unwrap());
        assert!(!dir
            .path()
            .join("bin")
            .join(format!("a4.tmp-{}", std::process::id()))
            .exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
        // Overwrite works too.
        fs::write(&src, "v2").unwrap();
        install_binary(&src, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"v2");
        assert!(same_file(&target, &target));
        assert!(!same_file(&target, &src));
    }

    #[test]
    fn removal_commands_match_origin() {
        let dir = tempfile::tempdir().unwrap();
        let a4 = platform::binary_file_name();

        // A Cargo install root that records a4-cli: pinned to that root.
        let cargo_home = dir.path().join(".cargo");
        fs::create_dir_all(cargo_home.join("bin")).unwrap();
        fs::write(
            cargo_home.join(".crates2.json"),
            r#"{"installs":{"a4-cli 0.63.0 (registry+https://github.com/rust-lang/crates.io-index)":{"bins":["a4"]}}}"#,
        )
        .unwrap();
        assert_eq!(
            removal_command(&cargo_home.join("bin").join(a4)),
            Some(format!(
                "cargo uninstall --root {} --bin a4 a4-cli",
                shell_literal(cargo_home.to_str().unwrap()).unwrap()
            ))
        );

        // A `.cargo/bin` copy without that metadata: no command.
        let other = dir.path().join("other/.cargo");
        fs::create_dir_all(other.join("bin")).unwrap();
        assert_eq!(removal_command(&other.join("bin").join(a4)), None);
        fs::write(
            other.join(".crates.toml"),
            "[v1]\n\"ripgrep 14.0.0\" = [\"rg\"]\n",
        )
        .unwrap();
        assert_eq!(removal_command(&other.join("bin").join(a4)), None);

        // `npm uninstall -g` acts on npm's global prefix, not this path.
        assert_eq!(
            removal_command(Path::new("/usr/local/lib/node_modules/.bin/a4")),
            None
        );
        assert!(removal_command(Path::new("/opt/bin/a4"))
            .unwrap()
            .contains("/opt/bin/a4"));
    }

    #[test]
    fn shell_literals_reject_control_characters() {
        assert_eq!(shell_literal("/tmp/a\nb"), None);
        assert_eq!(removal_command(Path::new("/opt/a\nb/a4")), None);
    }

    /// A pasted hint must name exactly the verified path: `$PROFILE`,
    /// `$(...)`, backticks, quotes and spaces stay literal in a POSIX shell,
    /// and in fish when it is installed.
    #[cfg(unix)]
    #[test]
    fn removal_hints_round_trip_through_the_shell() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("we'ird $PROFILE $(echo x) `id` \"q\" root");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(
            root.join(".crates2.json"),
            r#"{"installs":{"a4-cli 0.63.0":{"bins":["a4"]}}}"#,
        )
        .unwrap();
        let command = removal_command(&root.join("bin/a4")).unwrap();
        let args = command
            .strip_prefix("cargo uninstall --root ")
            .and_then(|rest| rest.strip_suffix(" --bin a4 a4-cli"))
            .unwrap_or_else(|| panic!("{command}"));
        for shell in shells() {
            let printed = std::process::Command::new(shell)
                .arg("-c")
                .arg(format!("printf %s {args}"))
                .env("PROFILE", "/elsewhere")
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8(printed.stdout).unwrap(),
                root.to_str().unwrap(),
                "{shell}"
            );
        }

        let other = dir.path().join("opt $HOME/bin/a4");
        let command = removal_command(&other).unwrap();
        let word = command.strip_prefix("rm -- ").unwrap();
        for shell in shells() {
            let printed = std::process::Command::new(shell)
                .arg("-c")
                .arg(format!("printf %s {word}"))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8(printed.stdout).unwrap(),
                other.to_str().unwrap(),
                "{shell}"
            );
        }
    }

    /// `sh`, plus fish when it is on PATH.
    #[cfg(unix)]
    fn shells() -> Vec<&'static str> {
        let fish = std::process::Command::new("fish")
            .args(["-c", "true"])
            .output()
            .is_ok_and(|out| out.status.success());
        if fish {
            vec!["sh", "fish"]
        } else {
            vec!["sh"]
        }
    }

    /// Fish reads `\\` and `\'` inside single quotes as escapes, so a path
    /// with a backslash has no literal that means the same path in both
    /// shells: the hint falls back to the neutral PATH advice.
    #[cfg(unix)]
    #[test]
    fn backslash_paths_get_no_removal_command() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("back\\\\slash");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(
            root.join(".crates2.json"),
            r#"{"installs":{"a4-cli 0.63.0":{"bins":["a4"]}}}"#,
        )
        .unwrap();
        assert_eq!(removal_command(&root.join("bin/a4")), None);
        assert_eq!(removal_command(Path::new("/opt/a\\b/a4")), None);
        assert_eq!(shell_literal("/opt/a\\b"), None);
    }
}
