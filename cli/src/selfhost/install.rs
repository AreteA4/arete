//! `a4 self install`: the downloaded binary finishes its own installation.
//!
//! Bootstrappers (`install.sh`, `install.ps1`, `npx @usearete/a4`) only
//! download and hand over; everything after that lives here so all three
//! behave identically: optional signature + checksum verification of the
//! running binary, copy into the install dir, receipt, PATH edits, shadow
//! warning, and the two machine-readable stdout lines agents parse:
//!
//! ```text
//! A4_BIN=/Users/x/.local/bin/a4
//! export PATH="$HOME/.local/bin:$PATH"
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use colored::Colorize;
use serde_json::{json, Value};

use super::latest::is_newer;
use super::path_edit;
use super::platform::{
    asset_name, binary_file_name, default_install_dir, platform_key, shadowing_binary,
};
use super::receipt::{self, Receipt, RECEIPT_SCHEMA_VERSION};
use super::{
    absolute, current_version, home_dir, install_binary, now_rfc3339, path_edits_disabled,
    print_final_lines, removal_command, same_file, shell_basename, InstallArgs,
};
use super::{keys, verify};
use crate::ui::symbols;

const SOURCES: &[&str] = &["sh", "ps1", "npm", "manual"];

pub fn run(args: InstallArgs, json: bool) -> Result<()> {
    if !SOURCES.contains(&args.source.as_str()) {
        bail!(
            "Unknown --source {:?}. Pass one of: {}",
            args.source,
            SOURCES.join(", ")
        );
    }
    let src = std::env::current_exe().context("Failed to locate the running a4 binary")?;
    let src = fs::canonicalize(&src).unwrap_or(src);
    let platform = platform_key()?;
    let asset = asset_name(platform);

    // 1. Verify (only when the bootstrapper handed us the release files).
    let verified = match (&args.checksums, &args.signature) {
        (Some(checksums), Some(signature)) => {
            verify::verify_release_asset(
                checksums,
                signature,
                &src,
                &asset,
                keys::MINISIGN_PUBLIC_KEY,
                &format!("a4-cli-v{}", current_version()),
            )?;
            log(&format!(
                "{} Verified minisign signature and sha256 for {asset}",
                symbols::SUCCESS.green().bold()
            ));
            true
        }
        _ => false,
    };

    // 2. Install dir.
    let install_dir = match args.install_dir {
        Some(dir) => absolute(&dir)?,
        None => absolute(&default_install_dir()?)?,
    };
    fs::create_dir_all(&install_dir)
        .with_context(|| format!("Failed to create {}", install_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&install_dir, fs::Permissions::from_mode(0o755));
    }
    let target = install_dir.join(binary_file_name());

    // 3. Copy (skip when re-running from the installed binary itself).
    let previous = Receipt::load().unwrap_or(None);
    let status = if target.exists() && same_file(&src, &target) {
        "unchanged"
    } else {
        if target.exists() && !args.force {
            if let Some(previous) = previous.as_ref().filter(|r| same_path(&r.binary, &target)) {
                if is_newer(&previous.version, current_version()) == Some(true) {
                    bail!(
                        "a4 {} at {} is newer than this binary ({}). Pass --force to overwrite it.",
                        previous.version,
                        target.display(),
                        current_version()
                    );
                }
            }
        }
        install_binary(&src, &target)?;
        "installed"
    };

    // 4. Receipt. There is one receipt, and `a4 self update`, `a4 doctor` and
    //    `a4 init` treat its binary as the install. A second install to
    //    another directory must not take it from a working install, so it
    //    moves only for the default directory, a reinstall of the recorded
    //    binary, or a recorded binary that no longer exists.
    let default_dir = absolute(&default_install_dir()?)?;
    let take_receipt = match previous.as_ref() {
        None => true,
        Some(previous) => {
            same_path(&previous.binary, &target)
                || !previous.binary.exists()
                || same_path(&install_dir, &default_dir)
        }
    };
    let modify_path = !(args.no_modify_path || path_edits_disabled());
    let receipt = Receipt {
        schema_version: RECEIPT_SCHEMA_VERSION,
        version: current_version().to_string(),
        binary: target.clone(),
        install_dir: install_dir.clone(),
        platform: platform.to_string(),
        source: args.source.clone(),
        install_source: Some(args.source.clone()),
        verified,
        modify_path,
        installed_at: now_rfc3339(),
    };
    let receipt_path = if take_receipt {
        receipt.save()?
    } else {
        receipt::receipt_path()?
    };

    // 5. PATH.
    let home = home_dir()?;
    let mut path_modified: Vec<PathBuf> = Vec::new();
    let env_disabled = std::env::var_os("A4_NO_MODIFY_PATH").is_some_and(|v| !v.is_empty());
    if !args.no_modify_path && !env_disabled {
        if modify_path {
            path_modified.extend(modify_system_path(&install_dir, &home)?);
        }
        // `$GITHUB_PATH` is the CI-specific PATH mechanism: it is honoured even
        // though rc-file edits are skipped under `CI`.
        if let Some(github_path) = path_edit::append_github_path(&install_dir)? {
            path_modified.push(github_path);
        }
    }

    // 6. Shadowing.
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    let shadowed_by =
        shadowing_binary(&path_env, &install_dir).filter(|other| !same_file(other, &target));

    // 7. Output.
    if json {
        let mut object = match serde_json::to_value(&receipt)? {
            Value::Object(map) => map,
            _ => unreachable!("receipt serialises to an object"),
        };
        object.insert("status".into(), json!(status));
        object.insert("receipt".into(), json!(receipt_path));
        object.insert("receiptUpdated".into(), json!(take_receipt));
        object.insert("pathModified".into(), json!(path_modified));
        object.insert("shadowedBy".into(), json!(shadowed_by));
        println!("{}", serde_json::to_string_pretty(&Value::Object(object))?);
    }
    match status {
        "installed" => log(&format!(
            "{} Installed a4 {} to {}",
            symbols::SUCCESS.green().bold(),
            receipt.version,
            target.display()
        )),
        _ => log(&format!(
            "{} a4 {} is already installed at {}",
            symbols::SUCCESS.green().bold(),
            receipt.version,
            target.display()
        )),
    }
    if let Some(previous) = previous.as_ref().filter(|_| !take_receipt) {
        log(&format!(
            "  {}",
            format!(
                "Install receipt unchanged: a4 self update and a4 doctor still use {}",
                previous.binary.display()
            )
            .dimmed()
        ));
    }
    if !verified {
        let note = if take_receipt {
            "Not verified: no --checksums/--signature given (recorded verified: false)"
        } else {
            "Not verified: no --checksums/--signature given"
        };
        log(&format!("  {}", note.dimmed()));
    }
    if !modify_path {
        log(&format!(
            "  {}",
            "PATH edits skipped (--no-modify-path, A4_NO_MODIFY_PATH or CI)".dimmed()
        ));
    } else if path_modified.is_empty() {
        log(&format!(
            "  {}",
            "PATH already configured; no rc files changed".dimmed()
        ));
    } else {
        let files: Vec<String> = path_modified
            .iter()
            .map(|p| display_home(p, &home))
            .collect();
        log(&format!(
            "  {}",
            format!("PATH: added to {}", files.join(", ")).dimmed()
        ));
    }
    if let Some(other) = &shadowed_by {
        log(&format!(
            "{} Another a4 at {} comes first on PATH and will shadow {}. {}",
            symbols::WARNING.yellow().bold(),
            other.display(),
            target.display(),
            shadow_advice(
                other,
                &src,
                previous.as_ref(),
                &target,
                &install_dir,
                removal_command(other)
            )
        ));
    }
    log(&format!(
        "  {}",
        "Open a new shell, or run the export line below, to use a4".dimmed()
    ));
    print_final_lines(&target, &install_dir, &home);
    Ok(())
}

/// rc files (Unix) or the user PATH (Windows). Returns what was modified.
fn modify_system_path(install_dir: &Path, home: &Path) -> Result<Vec<PathBuf>> {
    #[cfg(unix)]
    {
        path_edit::add_to_rc_files(install_dir, home, shell_basename().as_deref())
    }
    #[cfg(windows)]
    {
        let _ = (home, shell_basename());
        if path_edit::windows::add_to_user_path(install_dir)? {
            Ok(vec![PathBuf::from("HKCU\\Environment\\Path")])
        } else {
            Ok(Vec::new())
        }
    }
}

/// What to do about an `a4` that shadows `target` on PATH. `removal`, the
/// command that removes exactly `other` (if any), is offered only when
/// `other` is neither the running binary nor the recorded install, since
/// either may be the one the user depends on.
fn shadow_advice(
    other: &Path,
    running: &Path,
    recorded: Option<&Receipt>,
    target: &Path,
    install_dir: &Path,
    removal: Option<String>,
) -> String {
    let in_use = same_file(other, running) || recorded.is_some_and(|r| same_path(&r.binary, other));
    match removal.filter(|_| !in_use) {
        Some(command) => format!("Remove it with: {command}"),
        None => format!(
            "Run {} by its full path, or put {} first on PATH to make it the default.",
            target.display(),
            install_dir.display()
        ),
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || same_file(a, b)
}

fn display_home(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Human output goes to stderr; stdout is reserved for JSON and the final
/// `A4_BIN=` / `export PATH=` lines.
fn log(message: &str) {
    eprintln!("{message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded(binary: &Path) -> Receipt {
        Receipt {
            schema_version: RECEIPT_SCHEMA_VERSION,
            version: "0.13.0".into(),
            binary: binary.to_path_buf(),
            install_dir: binary.parent().unwrap().to_path_buf(),
            platform: "linux-x64".into(),
            source: "sh".into(),
            install_source: None,
            verified: true,
            modify_path: true,
            installed_at: "2026-09-10T12:00:00Z".into(),
        }
    }

    #[test]
    fn shadow_advice_never_deletes_the_recorded_or_running_binary() {
        let dir = tempfile::tempdir().unwrap();
        let working = dir.path().join("home/.local/bin/a4");
        let running = dir.path().join("tmp/a4");
        let scratch_dir = dir.path().join("scratch");
        let target = scratch_dir.join("a4");
        for path in [&working, &running] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "a4").unwrap();
        }

        let neutral = format!(
            "Run {} by its full path, or put {} first on PATH to make it the default.",
            target.display(),
            scratch_dir.display()
        );
        // The recorded install shadows the new copy.
        let cargo_uninstall =
            || Some("cargo uninstall --root \"/x/.cargo\" --bin a4 a4-cli".to_string());
        let advice = shadow_advice(
            &working,
            &running,
            Some(&recorded(&working)),
            &target,
            &scratch_dir,
            cargo_uninstall(),
        );
        assert_eq!(advice, neutral);
        // The running binary shadows the new copy (no receipt yet).
        let advice = shadow_advice(
            &running,
            &running,
            None,
            &target,
            &scratch_dir,
            cargo_uninstall(),
        );
        assert_eq!(advice, neutral);
        // Any other copy gets its removal command, when one targets exactly it.
        let cargo = dir.path().join("home/.cargo/bin/a4");
        let advice = shadow_advice(
            &cargo,
            &running,
            Some(&recorded(&working)),
            &target,
            &scratch_dir,
            cargo_uninstall(),
        );
        assert_eq!(
            advice,
            "Remove it with: cargo uninstall --root \"/x/.cargo\" --bin a4 a4-cli"
        );
        // No such command: the neutral hint.
        let advice = shadow_advice(
            &cargo,
            &running,
            Some(&recorded(&working)),
            &target,
            &scratch_dir,
            None,
        );
        assert_eq!(advice, neutral);
    }
}
