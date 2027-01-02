use std::path::{Path, PathBuf};

pub(crate) fn auxiliary_path(root: &Path, name: &str) -> Option<PathBuf> {
    if name.contains('\0') || Path::new(name).file_name()? != name {
        return None;
    }
    Some(root.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auxiliary_executables_must_be_local_names() {
        let root = Path::new("/data/app");
        for name in [
            "",
            ".",
            "..",
            "../outside",
            "/outside",
            "dir/tool",
            "tool\0suffix",
        ] {
            assert_eq!(auxiliary_path(root, name), None, "{name:?}");
        }
        assert_eq!(auxiliary_path(root, "helper"), Some(root.join("helper")));
    }
}
