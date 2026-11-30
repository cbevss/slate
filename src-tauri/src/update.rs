//! Automatic updates on launch.
//!
//! Slate checks the latest GitHub release's `latest.json` (signed with the
//! project's minisign key; unsigned or tampered updates are rejected).
//! - Windows and AppImage: the Tauri updater downloads, verifies and installs,
//!   then Slate restarts.
//! - Fedora / RPM installs: the .rpm and its .sig are downloaded, the signature
//!   is checked against the same minisign key, and only then is the local file
//!   installed with `pkexec dnf install` (KDE shows its normal admin prompt).
//! - Other Linux package installs (.deb): the UI is told an update exists.

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tauri_plugin_updater::UpdaterExt;

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const REPO: &str = "cbevss/slate";

pub fn auto_update_enabled() -> bool {
    crate::settings::get_bool("auto_update", true)
}

pub fn set_auto_update(on: bool) -> Result<(), String> {
    crate::settings::set("auto_update", on.into())
}

#[derive(Serialize, Clone)]
pub struct Status {
    pub state: &'static str, // "checking" | "current" | "downloading" | "installing" | "available" | "error"
    pub version: Option<String>,
    pub progress: Option<f64>,
    pub message: Option<String>,
}

fn emit(app: &AppHandle, s: Status) {
    let _ = app.emit("update-status", s);
}

#[cfg(target_os = "linux")]
fn installed_by_rpm() -> bool {
    std::process::Command::new("rpm").args(["-q", "slate"]).output().map(|o| o.status.success()).unwrap_or(false)
}

/// Check for an update and install it. `quiet` suppresses "you're up to date".
pub async fn run(app: AppHandle, quiet: bool) {
    let fail = |app: &AppHandle, m: String| {
        if !quiet {
            emit(app, Status { state: "error", version: None, progress: None, message: Some(m) })
        }
    };
    if !quiet {
        emit(&app, Status { state: "checking", version: None, progress: None, message: None });
    }
    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => return fail(&app, e.to_string()),
    };
    let update = match updater.check().await {
        Ok(Some(u)) => u,
        Ok(None) => {
            if !quiet {
                emit(&app, Status { state: "current", version: Some(app.package_info().version.to_string()), progress: None, message: None });
            }
            return;
        }
        Err(e) => return fail(&app, format!("Couldn't check for updates: {e}")),
    };
    let version = update.version.clone();
    // never restart while another app is waiting on a Slate Open/Save dialog
    if crate::picker::active() > 0 {
        return emit(&app, Status { state: "error", version: Some(version), progress: None, message: Some("Finish the open file dialog first, then check for updates again.".into()) });
    }

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("APPIMAGE").is_none() {
            if installed_by_rpm() {
                emit(&app, Status { state: "installing", version: Some(version.clone()), progress: None, message: None });
                let pubkey = updater_pubkey(&app);
                let v = version.clone();
                let ok = tauri::async_runtime::spawn_blocking(move || install_signed_rpm(&v, &pubkey))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                match ok {
                    Ok(()) => app.restart(),
                    Err(e) => return emit(&app, Status { state: "error", version: Some(version), progress: None, message: Some(format!("The update wasn't installed ({e}). You can try again from Ctrl+K.")) }),
                }
            }
            return emit(&app, Status { state: "available", version: Some(version), progress: None, message: Some(format!("https://github.com/{REPO}/releases/latest")) });
        }
    }

    emit(&app, Status { state: "downloading", version: Some(version.clone()), progress: Some(0.0), message: None });
    let mut got: u64 = 0;
    let app2 = app.clone();
    let v2 = version.clone();
    let res = update
        .download_and_install(
            move |chunk, total| {
                got += chunk as u64;
                if let Some(t) = total {
                    emit(&app2, Status { state: "downloading", version: Some(v2.clone()), progress: Some(got as f64 / t as f64), message: None });
                }
            },
            || {},
        )
        .await;
    match res {
        Ok(()) => app.restart(),
        Err(e) => emit(&app, Status { state: "error", version: Some(version), progress: None, message: Some(format!("The update couldn't be installed: {e}")) }),
    }
}

#[cfg(target_os = "linux")]
fn updater_pubkey(app: &AppHandle) -> String {
    app.config().plugins.0.get("updater").and_then(|u| u.get("pubkey")).and_then(|k| k.as_str()).unwrap_or_default().to_string()
}

/// True for plain versions like 1.2.3 or 1.2.3-beta.1 (nothing that could change the download path).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn safe_version(v: &str) -> bool {
    !v.is_empty() && v.len() <= 40 && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') && v.starts_with(|c: char| c.is_ascii_digit())
}

/// Checks a Tauri updater signature (base64 of a minisign .sig) over `data` with the app's public key.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[cfg(target_os = "linux")]
fn signature_ok(pubkey_b64: &str, sig_b64: &str, data: &[u8]) -> bool {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    let Ok(pk) = b64.decode(pubkey_b64.trim()) else { return false };
    let Ok(sig) = b64.decode(sig_b64.trim()) else { return false };
    let (Ok(pk), Ok(sig)) = (String::from_utf8(pk), String::from_utf8(sig)) else { return false };
    let Ok(pk) = minisign_verify::PublicKey::decode(&pk) else { return false };
    let Ok(sig) = minisign_verify::Signature::decode(&sig) else { return false };
    pk.verify(data, &sig, true).is_ok()
}

/// Downloads the release .rpm and its .sig, refuses anything not signed with Slate's key,
/// then installs that exact local file as root. dnf doesn't check signatures on
/// downloaded .rpm files, so without this check a swapped file would run as root.
#[cfg(target_os = "linux")]
fn install_signed_rpm(version: &str, pubkey: &str) -> Result<(), String> {
    if !safe_version(version) { return Err("unexpected version number".into()); }
    if pubkey.is_empty() { return Err("no update key".into()); }
    let name = format!("Slate-{version}-1.x86_64.rpm");
    let url = format!("https://github.com/{REPO}/releases/download/v{version}/{name}");
    let dir = std::env::temp_dir().join(format!("slate-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| e.to_string())?;
    }
    let rpm = dir.join(&name);
    let fetch = |u: &str, to: &std::path::Path| {
        std::process::Command::new("curl").args(["-fsSL", "--proto", "=https", "--max-time", "600", "-o"]).arg(to).arg(u)
            .status().map(|s| s.success()).unwrap_or(false)
    };
    let result = (|| {
        let sig_path = dir.join(format!("{name}.sig"));
        if !fetch(&url, &rpm) || !fetch(&format!("{url}.sig"), &sig_path) { return Err("download failed".to_string()); }
        let data = std::fs::read(&rpm).map_err(|e| e.to_string())?;
        let sig = std::fs::read_to_string(&sig_path).map_err(|e| e.to_string())?;
        if !signature_ok(pubkey, &sig, &data) { return Err("the download's signature didn't match".into()); }
        let ok = std::process::Command::new("pkexec").args(["dnf", "install", "-y"]).arg(&rpm).status().map(|s| s.success()).unwrap_or(false);
        if ok { Ok(()) } else { Err("dnf didn't finish".into()) }
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions() {
        assert!(safe_version("0.1.5"));
        assert!(safe_version("1.2.3-beta.1"));
        assert!(!safe_version("1.0/../../evil"));
        assert!(!safe_version("x1.0"));
        assert!(!safe_version(""));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rpm_signature_check() {
        // Made with `tauri signer` from a throwaway key, like the release workflow signs the .rpm.
        let pk = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDI4NTQ1NUM5NjM1OENFOTIKUldTU3psaGp5VlZVS1BIZnFwaHJ4QlZ5UzdhSjlRTmxzKzVhQVdDRFFsc1JhRnlqY0gwenE2dEMK";
        let sig = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVTU3psaGp5VlZVS0x6WTlJRjQzNC9FKzhvRFFvZCswWXJ3c1hkcGs2aHkrZmQyTUNhbnkzaTRGVkVuR20zbUY1dCs2K1Y4aG9tS1FjdGJUYVVjOWhVZ0ZNdnN5ZXpHYWdvPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk2MDUwNzM1CWZpbGU6ZGF0YS5iaW4KcC80aDJoNElwM3FPTXFVVE52bGNpQkd0ZE9qVWFlRnBBNGdEWVg1ZHRiVjRnSUhTT0gvWXNreFI4a3NSWVNpTzlmY3NsQ3BuYStQTFJ0TGFCTTJoQnc9PQo=";
        assert!(signature_ok(pk, sig, b"slate update test"));
        assert!(!signature_ok(pk, sig, b"slate update tesT"));
        assert!(!signature_ok(pk, "", b"slate update test"));
    }
}
