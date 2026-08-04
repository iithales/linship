use std::path::Path;

pub(crate) fn windows_to_wsl_path(path: &Path) -> Result<String, String> {
    let raw = path
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", path.display()))?;

    let mut chars = raw.chars();
    let drive = chars
        .next()
        .ok_or_else(|| format!("cannot convert path to WSL path: {raw}"))?;

    if chars.next() != Some(':') || chars.next() != Some('\\') {
        return Err(format!("cannot convert path to WSL path: {raw}"));
    }

    let rest: String = chars.collect();
    Ok(format!(
        "/mnt/{}/{}",
        drive.to_ascii_lowercase(),
        rest.replace('\\', "/")
    ))
}

pub(crate) fn bash_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::{bash_single_quote, windows_to_wsl_path};
    use std::path::Path;

    #[test]
    fn converts_windows_path_to_wsl_path() {
        assert_eq!(
            "/mnt/d/workspace/rust/xbuild",
            windows_to_wsl_path(Path::new(r"D:\workspace\rust\xbuild")).unwrap()
        );
    }

    #[test]
    fn rejects_non_windows_path_for_wsl_conversion() {
        assert!(windows_to_wsl_path(Path::new("/tmp/project")).is_err());
    }

    #[test]
    fn quotes_bash_strings() {
        assert_eq!("'a'\\''b'", bash_single_quote("a'b"));
    }
}
