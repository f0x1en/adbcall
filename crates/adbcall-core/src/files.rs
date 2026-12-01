//! Files on the phone: the camera folder.

use crate::phone::run_ok;
use crate::{Phone, Result, Shell};

/// Where the camera app saves photos and videos.
pub const CAMERA: &str = "/sdcard/DCIM/Camera";

/// A file on the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub struct RemoteFile {
    /// Full path on the phone.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// Last change, seconds since the Unix epoch.
    pub modified: i64,
}

impl<S: Shell> Phone<S> {
    /// Photos and videos in the camera folder, oldest first.
    ///
    /// # Errors
    /// [`crate::Error::Adb`] if the phone is unreachable.
    pub async fn camera_files(&self) -> Result<Vec<RemoteFile>> {
        let out = run_ok(
            self.shell(),
            &format!(
                "[ -d {CAMERA} ] && find {CAMERA} -maxdepth 1 -type f -exec stat -c '%s %Y %n' {{}} + || true"
            ),
        )
        .await?;
        let mut files = parse_stat(&out);
        files.sort_by_key(|f| f.modified);
        Ok(files)
    }
}

/// `stat -c '%s %Y %n'` lines: size, mtime, path (the path may contain spaces).
fn parse_stat(out: &str) -> Vec<RemoteFile> {
    out.lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, ' ');
            Some(RemoteFile {
                size: it.next()?.parse().ok()?,
                modified: it.next()?.parse().ok()?,
                path: it.next()?.to_owned(),
            })
        })
        .filter(|f| {
            // hidden files are the camera's temporary or trashed ones
            !f.path
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .starts_with('.')
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_sizes_times_and_paths_with_spaces() {
        let out = "463863 1791829932 /sdcard/DCIM/Camera/IMG_1.jpg\n\
                   12 1791829999 /sdcard/DCIM/Camera/my video.mp4\n\
                   5 1 /sdcard/DCIM/Camera/.pending-1.jpg\n\
                   garbage\n";
        let f = parse_stat(out);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].path, "/sdcard/DCIM/Camera/my video.mp4");
        assert_eq!((f[0].size, f[0].modified), (463_863, 1_791_829_932));
    }
}
