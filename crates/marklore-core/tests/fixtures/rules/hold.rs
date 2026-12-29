/// Puts the files `names` into `dir`, with `sub` as a folder. False when the
/// disk does not tell two of them apart: only a name that opens the very file
/// made under another one may be left out.
fn hold<'a>(dir: &std::path::Path, names: impl IntoIterator<Item = &'a str>) -> bool {
    use marklore_core::treeops::path_identity;
    let mut held: Vec<std::path::PathBuf> = Vec::new();
    let mut apart = true;
    for name in names {
        let path = dir.join(name);
        let made = if name == "sub" {
            std::fs::create_dir(&path)
        } else {
            std::fs::File::create_new(&path).map(drop)
        };
        if let Err(err) = made {
            let id = path_identity(&path);
            let same = id.is_some() && held.iter().any(|other| *other != path && path_identity(other) == id);
            assert!(same, "{}: {err}", path.display());
            apart = false;
        }
        held.push(path);
    }
    apart
}
