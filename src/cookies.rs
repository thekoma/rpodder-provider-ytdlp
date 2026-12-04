//! The cookies.txt an admin pastes: checked by `check`, and written to a
//! private file only while yt-dlp runs. Its text never reaches an argument,
//! an error or a log line.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const HEADER: &str = "# Netscape HTTP Cookie File";

/// Why the text is not a Netscape cookies.txt, or None when it is. Names a
/// line number, never a value.
pub fn problem(text: &str) -> Option<String> {
    let mut cookies = 0;
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    for (n, line) in text.lines().enumerate() {
        let line = line.trim_end();
        let comment = line.starts_with('#') && !line.starts_with("#HttpOnly_");
        if line.is_empty() || comment {
            continue;
        }
        if line.split('\t').count() != 7 {
            return Some(format!(
                "the cookies are not a cookies.txt: line {} does not have 7 tab-separated fields",
                n + 1
            ));
        }
        cookies += 1;
    }
    (cookies == 0).then(|| "the cookies are not a cookies.txt: no cookie lines".to_owned())
}

/// LF line ends, no BOM, the Netscape header first, a final newline: what
/// yt-dlp's cookie jar loads.
pub fn normalize(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut out = String::with_capacity(text.len() + HEADER.len() + 2);
    if !(first.starts_with(HEADER) || first.starts_with("# HTTP Cookie File")) {
        out.push_str(HEADER);
        out.push('\n');
    }
    out.push_str(&text);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// A mode 0600 file holding the cookies, removed when dropped.
pub struct CookieFile(PathBuf);

impl CookieFile {
    /// A new file with a name of this process only, in `dir`.
    pub fn write(dir: &Path, text: &str) -> std::io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let path = dir.join(format!(".cookies-{}-{nanos}.txt", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let file_guard = Self(path);
        file.write_all(normalize(text).as_bytes())?;
        Ok(file_guard)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for CookieFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const LINE: &str = ".youtube.com\tTRUE\t/\tTRUE\t1800000000\tSID\tsecret-value";

    #[test]
    fn a_cookies_txt_passes() {
        let text = format!("# Netscape HTTP Cookie File\n\n{LINE}\r\n#HttpOnly_{LINE}\n");
        assert_eq!(problem(&text), None);
    }

    #[test]
    fn spaces_for_tabs_name_the_line_but_not_the_value() {
        let text = format!("{LINE}\n.youtube.com TRUE / TRUE 1800000000 SID secret-value\n");
        let why = problem(&text).unwrap();
        assert!(why.contains("line 2"), "{why}");
        assert!(!why.contains("secret"), "{why}");
        assert_eq!(
            problem("# just a comment\n").unwrap(),
            "the cookies are not a cookies.txt: no cookie lines"
        );
    }

    #[test]
    fn normalize_adds_the_header_and_lf_endings() {
        assert_eq!(
            normalize(&format!("\u{feff}{LINE}\r\n")),
            format!("{HEADER}\n{LINE}\n")
        );
        let with_header = format!("# HTTP Cookie File\n{LINE}\n");
        assert_eq!(normalize(&with_header), with_header);
    }

    #[test]
    fn the_file_is_private_and_goes_away() {
        let dir = tempfile::tempdir().unwrap();
        let file = CookieFile::write(dir.path(), LINE).unwrap();
        let path = file.path().to_path_buf();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{HEADER}\n{LINE}\n")
        );
        drop(file);
        assert!(!path.exists());
    }
}
