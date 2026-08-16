use std::collections::BTreeSet;
use std::path::{Component, Path};

use crate::error::{FailureCode, LauncherError};

const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn validate_managed_paths<'a>(
    paths: impl IntoIterator<Item = &'a str>,
) -> Result<(), LauncherError> {
    let mut files = BTreeSet::new();

    for raw in paths {
        validate_relative_path(raw)?;
        let folded = raw.to_ascii_lowercase();
        if !files.insert(folded.clone()) {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }

        let mut prefix = String::new();
        for part in folded.split('/').take(folded.split('/').count() - 1) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            if files.contains(&prefix) {
                return Err(LauncherError::of(FailureCode::UnsafePath));
            }
        }
        if files
            .iter()
            .any(|existing| existing.starts_with(&(folded.clone() + "/")))
        {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
    }

    Ok(())
}

fn validate_relative_path(raw: &str) -> Result<(), LauncherError> {
    if raw.is_empty()
        || raw.contains('\0')
        || raw.contains('\\')
        || raw.starts_with('/')
        || raw.contains("//")
        || Path::new(raw).components().any(|component| {
            matches!(
                component,
                Component::Prefix(_)
                    | Component::RootDir
                    | Component::ParentDir
                    | Component::CurDir
            )
        })
    {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }

    for part in raw.split('/') {
        let stem = part.split('.').next().unwrap_or_default();
        if part.ends_with([' ', '.'])
            || part.contains(':')
            || part.chars().any(|character| {
                character < ' ' || matches!(character, '<' | '>' | '"' | '|' | '?' | '*')
            })
            || WINDOWS_RESERVED_NAMES
                .iter()
                .any(|reserved| stem.eq_ignore_ascii_case(reserved))
        {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_that_are_unsafe_on_windows() {
        for path in [
            "../x",
            "/x",
            "C:/x",
            "//server/share",
            r"\\?\C:\x",
            "a:x",
            "CON",
            "aux.txt",
            "name. ",
            "a//b",
            "a/<b",
        ] {
            assert_eq!(
                validate_managed_paths([path]),
                Err(LauncherError::of(FailureCode::UnsafePath)),
                "{path}"
            );
        }
    }

    #[test]
    fn rejects_case_collisions_and_file_prefixes() {
        assert_eq!(
            validate_managed_paths(["A/file", "a/FILE"]),
            Err(LauncherError::of(FailureCode::UnsafePath))
        );
        assert_eq!(
            validate_managed_paths(["a", "a/file"]),
            Err(LauncherError::of(FailureCode::UnsafePath))
        );
    }
}
