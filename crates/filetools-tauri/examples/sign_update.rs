//! Build-machine only. Never linked into the desktop application.
use base64::{engine::general_purpose::STANDARD, Engine};
use filetools_core::SecretProtector;
use filetools_tauri::{updates, DpapiProtector};
use minisign::{KeyPair, PublicKey, SecretKey};
use std::{env, fs, io::Write, path::PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let path = PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("Missing Windows profile")?)
        .join("FileToolsRelease")
        .join("signing-key.dpapi");
    let command = env::args().nth(1);
    if command.as_deref() == Some("init") {
        fs::create_dir_all(path.parent().unwrap())?;
        let pair = KeyPair::generate_unencrypted_keypair()?;
        let protected = DpapiProtector.protect(&pair.sk.to_bytes())?;
        fs::File::create_new(&path)?.write_all(&protected)?;
        println!("{}", STANDARD.encode(pair.pk.to_box()?.to_string()));
        return Ok(());
    }
    let secret = SecretKey::from_bytes(&DpapiProtector.unprotect(&fs::read(path)?)?)?;
    let public = PublicKey::from_secret_key(&secret)?;
    let key = public.to_box()?.to_string();
    if command.as_deref() == Some("public") {
        println!("{}", STANDARD.encode(key));
        return Ok(());
    }
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../src-tauri/tauri.conf.json"))?;
    let version = env!("CARGO_PKG_VERSION");
    if config["version"] != version
        || config["plugins"]["updater"]["pubkey"] != STANDARD.encode(&key)
    {
        return Err("Release key or version does not match the desktop configuration".into());
    }
    let directory = PathBuf::from(command.ok_or("Expected release directory")?);
    let name = format!("FileTools_{version}_x64-setup.exe");
    let installer = fs::read(directory.join(&name))?;
    if !installer.starts_with(b"MZ") {
        return Err("Expected Windows installer".into());
    }
    let comment = format!("file:{name}\tversion:{version}");
    let signature =
        minisign::sign(Some(&public), &secret, &installer[..], Some(&comment), None)?.to_string();
    let parsed = minisign_verify::Signature::decode(&signature)?;
    minisign_verify::PublicKey::decode(&key)?.verify(&installer, &parsed, false)?;
    if parsed.trusted_comment() != comment {
        return Err("Incorrect signed version".into());
    }
    let encoded = STANDARD.encode(signature);
    let manifest = serde_json::json!({
        "version": version, "pub_date": chrono::Utc::now().to_rfc3339(),
        "platforms": {"windows-x86_64": {
            "signature": encoded,
            "url": updates::installer_url(version)
        }}
    });
    fs::write(directory.join(format!("{name}.sig")), encoded)?;
    fs::write(
        directory.join("latest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(())
}
