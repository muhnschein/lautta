// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::{check_name, Core};
use crate::app_operations::free_name;
use crate::error::{Error, ErrorKind, Result};
use crate::org::RecentKind;
use crate::provider::{list_all, no_progress, Disposition, Lane, ProgressSink, RenameMode, WriteOptions};
use crate::uri::Uri;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{Seek, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const EXTENSION: &str = ".pdf";
const NAMES_TRIED: usize = 1000;

#[must_use]
pub fn scan_part_name(final_name: &[u8]) -> Vec<u8> {
    crate::transfer::exec::own_temp_name(final_name)
}

#[must_use]
pub fn pdf_file_name(name: &str) -> String {
    let name = name.trim();
    if name.to_lowercase().ends_with(EXTENSION) {
        name.to_owned()
    } else {
        format!("{name}{EXTENSION}")
    }
}

fn opened(path: &Path) -> Result<File> {
    Ok(File::open(path)?)
}

fn spooled(path: &Path, text: &str) -> Result<File> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)?;
    std::fs::remove_file(path)?;
    file.write_all(text.as_bytes())?;
    file.rewind()?;
    Ok(file)
}

impl Core {
    pub async fn save_scan(
        &self,
        pdf: &Path,
        dest_dir: &Uri,
        name: &str,
        progress: ProgressSink,
    ) -> Result<Uri> {
        let source = pdf.to_path_buf();
        self.save_new(move || opened(&source), dest_dir, &pdf_file_name(name), progress)
            .await
    }

    pub async fn save_shared_text(&self, text: String, dest_dir: &Uri, name: &str) -> Result<Uri> {
        let spool = self
            .paths
            .cache_dir()
            .join(OsStr::from_bytes(&scan_part_name(b"shared")));
        let saved = self
            .save_new(
                move || spooled(&spool, &text),
                dest_dir,
                &name.replace('/', "-"),
                no_progress(),
            )
            .await?;
        self.note_viewed(&saved, RecentKind::Transferred);
        Ok(saved)
    }

    async fn save_new(
        &self,
        open: impl FnOnce() -> Result<File> + Send + 'static,
        dest_dir: &Uri,
        file_name: &str,
        progress: ProgressSink,
    ) -> Result<Uri> {
        let provider = self.provider(&dest_dir.location)?;
        if !provider.capabilities().writable() {
            return Err(Error::kind(ErrorKind::ReadOnlyFilesystem));
        }
        check_name(&*provider, file_name.as_bytes()).await?;
        let mut taken: HashSet<Vec<u8>> = list_all(provider.as_ref(), &dest_dir.path, Lane::Interactive)
            .await?
            .into_iter()
            .map(|e| e.name)
            .collect();
        let final_name = free_name(file_name.as_bytes(), &taken);
        let part = dest_dir.join(&scan_part_name(&final_name))?;
        let (file, size) = tokio::task::spawn_blocking(move || -> Result<(File, u64)> {
            let file = open()?;
            let size = file.metadata()?.len();
            Ok((file, size))
        })
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))??;
        let opts = WriteOptions {
            disposition: Disposition::Create,
            size: Some(size),
            ..WriteOptions::default()
        };
        let uploaded = provider
            .upload_from(OwnedFd::from(file), &part.path, opts, progress)
            .await;
        if let Err(e) = uploaded {
            if e.kind != ErrorKind::AlreadyExists {
                provider.remove_file(&part.path).await.ok();
            }
            return Err(e);
        }
        for _ in 0..NAMES_TRIED {
            let free = free_name(file_name.as_bytes(), &taken);
            let target = dest_dir.join(&free)?;
            let placed = provider
                .rename(&part.path, &target.path, RenameMode::NoReplace)
                .await;
            match placed {
                Ok(()) => {
                    self.invalidate(dest_dir);
                    return Ok(target);
                }
                Err(e) if e.kind == ErrorKind::AlreadyExists => {
                    taken.insert(free);
                }
                Err(e) => {
                    provider.remove_file(&part.path).await.ok();
                    return Err(e);
                }
            }
        }
        provider.remove_file(&part.path).await.ok();
        Err(Error::kind(ErrorKind::AlreadyExists))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_use_the_same_part_format_as_transfers_on_interop_servers() {
        let written = netvfs_bridge_proto::fake::replay::contract_dir().join("names/written.json");
        let contract: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(written).unwrap()).unwrap();
        let listed: Vec<(Vec<u8>, Vec<u8>)> = contract["names"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["consumer"] == "lautta")
            .map(|n| {
                let field = |k: &str| n[k].as_str().unwrap().as_bytes().to_vec();
                (field("name"), field("final"))
            })
            .collect();
        let transfer = "report ä.pdf".as_bytes();
        let scan = b"Scan 2026-11-29.pdf";
        let part = scan_part_name(transfer);
        assert_ne!(part, scan_part_name(transfer));
        let pattern = crate::transfer::exec::temp_name_for(transfer, 1, 0);
        let prefix = b".report ".len() + "ä.pdf.lautta-".len();
        assert_eq!(&part[..prefix], &pattern[..prefix]);
        assert_eq!(&part[prefix + 8..], b".partial");
        assert!(part[prefix..prefix + 8].iter().all(u8::is_ascii_hexdigit));
        assert_eq!(
            listed,
            [
                (
                    crate::transfer::exec::temp_name_for(transfer, 1, 0),
                    transfer.to_vec()
                ),
                (b".Scan 2026-11-29.pdf.lautta-part".to_vec(), scan.to_vec()),
            ]
        );
    }

    #[test]
    fn pdf_extension_is_added_once() {
        assert_eq!(pdf_file_name("Scan 2026-11-12"), "Scan 2026-11-12.pdf");
        assert_eq!(pdf_file_name("  letter  "), "letter.pdf");
        assert_eq!(pdf_file_name("a.pdf"), "a.pdf");
        assert_eq!(pdf_file_name("A.PDF"), "A.PDF");
        assert_eq!(pdf_file_name("v1.2"), "v1.2.pdf");
        assert_eq!(pdf_file_name(""), ".pdf");
    }
}
