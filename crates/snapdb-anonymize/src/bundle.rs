use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use tar::{Archive, Builder};

use crate::{AnonymizeError, crypto};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleManifest {
    pub schema_version: String,
    pub engine: String,
    pub blake3_digest: String,
    pub anonymized: bool,
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_file: Option<String>,
    pub size_bytes: u64,
    pub created_at: i64,
}

pub fn pack_snap_archive(
    db_path: &Path,
    manifest: &BundleManifest,
    out_path: &Path,
) -> Result<(), AnonymizeError> {
    pack_snap_archive_with_options(db_path, "db.sqlite", manifest, out_path, None)
}

pub fn pack_snap_archive_with_options(
    payload_path: &Path,
    payload_entry_name: &str,
    manifest: &BundleManifest,
    out_path: &Path,
    passphrase: Option<&str>,
) -> Result<(), AnonymizeError> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let zstd_bytes = build_zstd_tar_bytes(payload_path, payload_entry_name, manifest)?;
    let final_bytes = match passphrase {
        Some(pass) => crypto::encrypt_bytes(&zstd_bytes, pass)?,
        None => zstd_bytes,
    };
    fs::write(out_path, final_bytes)?;
    Ok(())
}

fn build_zstd_tar_bytes(
    payload_path: &Path,
    payload_entry_name: &str,
    manifest: &BundleManifest,
) -> Result<Vec<u8>, AnonymizeError> {
    let encoder = zstd::stream::write::Encoder::new(Vec::new(), 3)?;
    let mut tar = Builder::new(encoder);

    let manifest_bytes =
        serde_json::to_vec_pretty(manifest).map_err(|e| AnonymizeError::Archive(e.to_string()))?;
    let mut header = tar::Header::new_gnu();
    header.set_size(manifest_bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "manifest.json", manifest_bytes.as_slice())?;

    let mut payload_file = File::open(payload_path)?;
    tar.append_file(payload_entry_name, &mut payload_file)?;

    let encoder = tar.into_inner()?;
    let bytes = encoder.finish()?;
    Ok(bytes)
}

pub fn unpack_and_verify_snap(
    in_path: &Path,
    dest_db_path: &Path,
) -> Result<BundleManifest, AnonymizeError> {
    unpack_and_verify_snap_with_options(in_path, dest_db_path, Some("db.sqlite"), None)
}

pub fn unpack_and_verify_snap_with_options(
    in_path: &Path,
    dest_payload_path: &Path,
    expected_entry_name: Option<&str>,
    passphrase: Option<&str>,
) -> Result<BundleManifest, AnonymizeError> {
    if let Some(parent) = dest_payload_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let raw_bytes = fs::read(in_path)?;
    let zstd_bytes = if crypto::is_encrypted(&raw_bytes) {
        let pass = passphrase.ok_or(AnonymizeError::PassphraseRequired)?;
        crypto::decrypt_bytes(&raw_bytes, pass)?
    } else {
        raw_bytes
    };

    let decoder = zstd::stream::read::Decoder::new(Cursor::new(zstd_bytes))?;
    let mut archive = Archive::new(decoder);

    let mut manifest: Option<BundleManifest> = None;
    let mut extracted_payload = false;

    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let path = entry.path()?.to_string_lossy().into_owned();
        if path == "manifest.json" {
            if !entry.header().entry_type().is_file() {
                return Err(AnonymizeError::Archive(
                    "manifest.json in .snap archive must be a regular file".into(),
                ));
            }
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            let parsed: BundleManifest =
                serde_json::from_slice(&buf).map_err(|e| AnonymizeError::Archive(e.to_string()))?;
            manifest = Some(parsed);
        } else {
            let expected = expected_entry_name.unwrap_or("db.sqlite");
            if path == expected
                || (expected_entry_name.is_none() && (path == "db.sqlite" || path == "db.pgdump"))
            {
                if !entry.header().entry_type().is_file() {
                    return Err(AnonymizeError::Archive(format!(
                        "{path} in .snap archive must be a regular file"
                    )));
                }
                entry.unpack(dest_payload_path)?;
                extracted_payload = true;
            }
        }
    }

    let manifest = manifest
        .ok_or_else(|| AnonymizeError::Archive("missing manifest.json in .snap archive".into()))?;
    if !extracted_payload {
        return Err(AnonymizeError::Archive(format!(
            "missing {} in .snap archive",
            expected_entry_name.unwrap_or("payload")
        )));
    }

    let actual_digest = hash_file_blake3(dest_payload_path)?;
    if actual_digest != manifest.blake3_digest {
        let _ = fs::remove_file(dest_payload_path);
        return Err(AnonymizeError::ChecksumMismatch {
            expected: manifest.blake3_digest,
            actual: actual_digest,
        });
    }

    Ok(manifest)
}

pub fn hash_file_blake3(path: &Path) -> Result<String, AnonymizeError> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}
