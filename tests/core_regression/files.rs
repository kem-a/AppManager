use super::*;

fn writable(path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o200 != 0
}

pub fn test_recursive_delete() {
    let root = make_tmp("appmanager-delete");
    let outside = path!(root, "outside");
    let tree = path!(root, "tree");
    mkdir(&path!(tree, "nested", "empty"));
    mkdir(&outside);
    let kept = path!(outside, "keep");
    write_text(&kept, "keep");
    write_text(&path!(tree, "nested", "file"), "delete");
    symlink(&outside, &path!(tree, "link"));
    chmod(&outside, 0o500);
    chmod(&path!(tree, "nested"), 0o555);
    chmod(&tree, 0o555);
    file_utils::remove_dir_recursive(&tree);
    // The link's target is not part of the tree: neither emptied nor made writable.
    assert!(util::is_dir(&outside) && !writable(&outside));
    chmod(&outside, 0o700);
    assert!(!exists(&tree));
    assert!(exists(&kept));
    let link = path!(root, "root-link");
    symlink(&outside, &link);
    file_utils::remove_dir_recursive(&link);
    assert!(!util::is_symlink(&link));
    assert!(exists(&kept));
    symlink(&path!(root, "missing"), &link);
    file_utils::remove_dir_recursive(&link);
    assert!(!util::is_symlink(&link));
    file_utils::remove_dir_recursive(&root);
}

// An AppDir whose directories are all 0555, as Nix builds pack it (issue #277):
// fixture.desktop plus fixture.metainfo.xml and fixture.appdata.xml in usr/share/metainfo.
const READ_ONLY_SQUASHFS: &str = "aHNxcwcAAAAAAAAAAAACAAEAAAABABEAwAIBAAQAAADAAAAAAAAAALUBAAAAAAAArQEAAAAAAAD//////////6gAAAAAAAAA+AAA\
    AAAAAAB6AQAAAAAAAJ8BAAAAAAAAW0Rlc2t0b3AgRW50cnldClR5cGU9QXBwbGljYXRpb24KTmFtZT1GaXh0dXJlCkV4ZWM9Zml4\
    dHVyZQo8Y29tcG9uZW50Lz4KTgB42mNiUGFkgAI4AwqsgZgJSZ4VTY4XTZ4NizwjQy5cngVKMwGxGxAzo8kzI9HyDM5gdcjyTEjy\
    MgzxDOxo8uxI8oYMFQwcDAwMAMBuBQRuAHjaY2SAAFYgVgBiJgYhhrTMipLSolS9xIKClMSSRL2K3BwHBkaglDBcKje1JDEzLy0f\
    JAc1gYEFiBOAmJGBnQEmD5NjBuIGsBwLQ3FGYlEqI1QCRjMx8MENT0ktzi7JL1gAlATZWlpcBADwhB7AEIBgAAAAAAAAAEgAAAEA\
    AAAAaAEAAAAAAAAbAHjaY2CAgAVQugFKJ0BpBSjtAKUPQGkASzgCoYIBAAAAAAAABIAAAAAApwEAAAAAAAA=";
const READ_ONLY_DWARFS: &str = "RFdBUkZTAgWLxUKf/2B4U8GJD/cdVnhhoi2rvss32H1OG5tQ85+PRhBWAlekiXUlAAAAAAAAAABIAAAAAAAAAFtEZXNrdG9wIEVu\
    dHJ5XQpUeXBlPUFwcGxpY2F0aW9uCk5hbWU9Rml4dHVyZQpFeGVjPWZpeHR1cmUKPGNvbXBvbmVudC8+CkRXQVJGUwIFXE2s2ShI\
    7BPPpdwH4kHZR9548I8jOiIygZ0KzG3tDahej4XjWaI7+QEAAAAHAAIAfwEAAAAAAAAotS/9YGoCrQsA1hI8LGBvGgPIMAzD4ZKx\
    GJmAAhaiKIoKdFleYXEOZVte9JugGWiVEIJOwGjfaG8ZMAAxADAAH014d9Oj3W4feLlBpl1pt2XantHrAt4pCQByAkK2e72SKPhl\
    W61091tQexFLeoCG2QZDZhRf3nIFE374l3BhIb9yv54gJ5Wl10lkCeTrXiSw9gZxXLNxdtSxVNywZHwLManFHWs6XNzSjMP1vNhb\
    TreavbmlnFiwjT/bwtyCA0hZj4hRyBOBrl2oA1Xus9mOd0sRo3e/pahFb5aeFr/sjP3ZshN253Ln68zkTtflk52tK0d2rpYM2al6\
    fNwZaKgR8FoqqhSGzTAlmOE2kaXEKFBo2g0EzLzaXsVgLseNO+dZd/CgKIWUIzK4qhRjTySOFwtiWu6tY3CT9q/dRMrmqHbFThIF\
    YLjJwC85glRJKSkXxt2QIOpNAqdURI6z2TbKhwKtRIJmh7W/QJQqCCCPgjgYMpZAKnTUAbjh0K2qAURXQVJGUwIFj+/ksqJhvvxo\
    l1lKGuMHDEcf1qNuZqqgyUQ6hHC0VNfKRuAwPa5+1QIAAAAIAAIAiAAAAAAAAAAotS/9IIz9AwAEB8rW6/dyAACA1X+wzfg2vv93\
    QMC+NwRMcpcccCRtQSSBQNhQGyoDbGliZHdhcmZzIHYwLjE1LjhmaXh0dXJlLmFwcGRhdGEueG1sZGVza3RvcG1ldGFpbmZvc2hh\
    cmV1c3KAicjmGxoBAAAAAAAAAAAEAC8EjApcJjHFiGkGRFdBUkZTAgUFa/f5OclcFIMwvdjOUq0YyRs80h8rNhuwCP9TtTyn3y/I\
    B2lKrjMqAwAAAAkAAAAgAAAAAAAAAAAAAAAAAAAAiAAAAAAABwBHAgAAAAAIAA8DAAAAAAkA";

fn check_read_only_appimage(tool: &str, payload: &str) {
    if glib::find_program_in_path(tool).is_none() {
        skip(&format!("{tool} not installed"));
        return;
    }
    let root = make_tmp("appmanager-read-only");
    let appimage = path!(root, "fixture.AppImage");
    // Bare ELF64 header: the section table offset (64) is where the payload starts.
    let mut data = vec![0u8; 64];
    data[..6].copy_from_slice(b"\x7fELF\x02\x01");
    data[40] = 64;
    data.extend(glib::base64_decode(payload));
    write_text(&appimage, data);

    let temp = path!(root, "temp");
    mkdir(&temp);
    let desktop = app_image_assets::extract_desktop_entry(&appimage, &temp).unwrap();
    assert_eq!(
        DesktopEntry::open(&desktop).get_string("Name").as_deref(),
        Some("Fixture")
    );
    // Two patterns match one directory, so the second lands in what the first unpacked.
    app_image_assets::extract_version_from_metainfo(&appimage, &temp, None, None);
    let metainfo = path!(temp, "metainfo", "usr", "share", "metainfo");
    assert!(exists(&path!(metainfo, "fixture.metainfo.xml")));
    assert!(exists(&path!(metainfo, "fixture.appdata.xml")));

    file_utils::remove_dir_recursive(&root);
    assert!(!exists(&root));
}

pub fn test_read_only_squashfs() {
    check_read_only_appimage("unsquashfs", READ_ONLY_SQUASHFS);
}

pub fn test_read_only_dwarfs() {
    check_read_only_appimage("dwarfsextract", READ_ONLY_DWARFS);
}

// The .hidden list names every portable app's folders and leftover ones, is removed
// when off, and a list AppManager did not write is never touched.
pub fn test_hidden_folders() {
    let dir = make_tmp("appmanager-hidden");
    let list = path!(dir, hidden_folders::FILENAME);
    let mut record = InstallationRecord::new("hidden-test", "Hidden", InstallMode::Portable);
    record.installed_path = path!(dir, "Hidden.AppImage");
    let records = [record];
    mkdir(&path!(dir, "Old.AppImage.sandbox"));
    write_text(&path!(dir, "notes.config"), "");
    hidden_folders::sync(&dir, &records, true);
    let content = read_text(&list);
    assert!(
        content
            == "# Managed by AppManager\nHidden.AppImage.config\nHidden.AppImage.home\nHidden.AppImage.sandbox\nOld.AppImage.sandbox\n"
    );
    hidden_folders::sync(&dir, &[], false);
    assert!(!exists(&list));
    write_text(&list, "mine\n");
    hidden_folders::sync(&dir, &records, true);
    hidden_folders::sync(&dir, &records, false);
    let content = read_text(&list);
    assert!(content == "mine\n");
    file_utils::remove_dir_recursive(&dir);
}
