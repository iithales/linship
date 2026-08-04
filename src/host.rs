use std::env;

pub(crate) fn detect_host() -> HostOs {
    if let Ok(value) = env::var("XBUILD_OS_OVERRIDE") {
        return HostOs::from_name(&value);
    }

    HostOs::from_name(env::consts::OS)
}

pub(crate) enum HostOs {
    Windows,
    Linux,
    Macos,
    Unknown(String),
}

impl HostOs {
    fn from_name(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "windows" => Self::Windows,
            "linux" => Self::Linux,
            "macos" | "darwin" => Self::Macos,
            other => Self::Unknown(other.to_string()),
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Macos => "macos",
            Self::Unknown(value) => value.as_str(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::HostOs;

    #[test]
    fn detects_macos_alias() {
        assert!(matches!(HostOs::from_name("darwin"), HostOs::Macos));
    }
}
