use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tar::{Archive, Builder};

use crate::AnonymizeError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleManifest {
    pub schema_version: String,
    pub engine: String,
    pub blake3_digest: String,
    pub anonymized: bool,
    pub size_bytes: u64,
    pub created_at: i64,
}

pub fn pack_snap_archive(
    db_path: &Path,
    manifest: &BundleManifest,
    out_path: &Path,
) -> Result<(), AnonymizeError> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let out_file = File::create(out_path)?;
    let encoder = zstd::stream::write::Encoder::new(out_file, 3)?;
    let mut tar = Builder::new(encoder);

    let manifest_bytes =
        serde_json::to_vec_pretty(manifest).map_err(|e| AnonymizeError::Archive(e.to_string()))?;
    let mut header = tar::Header::new_gnu();
    header.set_size(manifest_bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "manifest.json", manifest_bytes.as_slice())?;

    let mut db_file = File::open(db_path)?;
    tar.append_file("db.sqlite", &mut db_file)?;

    let encoder = tar.into_inner()?;
    encoder.finish()?;
    Ok(())
}

pub fn unpack_and_verify_snap(
    in_path: &Path,
    dest_db_path: &Path,
) -> Result<BundleManifest, AnonymizeError> {
    if let Some(parent) = dest_db_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let in_file = File::open(in_path)?;
    let decoder = zstd::stream::read::Decoder::new(in_file)?;
    let mut archive = Archive::new(decoder);

    let mut manifest: Option<BundleManifest> = None;
    let mut extracted_db = false;

    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let path = entry.path()?.to_string_lossy().into_owned();
        match path.as_str() {
            "manifest.json" => {
                if !entry.header().entry_type().is_file() {
                    return Err(AnonymizeError::Archive(
                        "manifest.json in .snap archive must be a regular file".into(),
                    ));
                }
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf)?;
                let parsed: BundleManifest = serde_json::from_slice(&buf)
                    .map_err(|e| AnonymizeError::Archive(e.to_string()))?;
                manifest = Some(parsed);
            }
            "db.sqlite" => {
                if !entry.header().entry_type().is_file() {
                    return Err(AnonymizeError::Archive(
                        "db.sqlite in .snap archive must be a regular file".into(),
                    ));
                }
                entry.unpack(dest_db_path)?;
                extracted_db = true;
            }
            _ => {}
        }
    }

    let manifest = manifest
        .ok_or_else(|| AnonymizeError::Archive("missing manifest.json in .snap archive".into()))?;
    if !extracted_db {
        return Err(AnonymizeError::Archive(
            "missing db.sqlite in .snap archive".into(),
        ));
    }

    let actual_digest = hash_file_blake3(dest_db_path)?;
    if actual_digest != manifest.blake3_digest {
        let _ = fs::remove_file(dest_db_path);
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
