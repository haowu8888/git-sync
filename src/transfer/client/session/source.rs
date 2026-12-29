use super::*;
use crate::transfer::protocol::hash_prefix;
use scan::LocalFile;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Seek, SeekFrom};

pub(super) struct Target<'a> {
    pub index: usize,
    pub local: &'a LocalFile,
    pub resume: Option<&'a ResumeEntry>,
}

impl Target<'_> {
    pub(super) fn open(&self) -> Result<(File, u64, Sha256)> {
        let path = &self.local.disk_path;
        let mut file =
            File::open(path).with_context(|| format!("打开文件 {} 失败", path.display()))?;
        let size = file.metadata()?.len();
        if size != self.local.entry.size {
            bail!("文件 {} 在传输期间大小发生变化，请重新发送", path.display());
        }
        if let Some(ResumeEntry::Partial {
            offset,
            prefix_sha256,
            ..
        }) = self.resume
        {
            if *offset > 0 && *offset <= size {
                let (prefix, hasher) = hash_prefix(&mut file, *offset)?;
                if prefix == *prefix_sha256 {
                    return Ok((file, *offset, hasher));
                }
                file.seek(SeekFrom::Start(0))?;
            }
        }
        Ok((file, 0, Sha256::new()))
    }
}
