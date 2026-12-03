use std::fs::{File, FileTimes, remove_file, set_times, set_times_nofollow, symlink_metadata};
use std::os::unix::fs::symlink;
use std::time::{Duration, UNIX_EPOCH};

fn main() {
    let path = std::env::temp_dir().join(format!("flux-file-times-{}", std::process::id()));
    let file = File::create_new(&path).unwrap();
    let accessed = UNIX_EPOCH + Duration::from_secs(1_234_567);
    let modified = UNIX_EPOCH - Duration::from_secs(8);
    file.set_times(
        FileTimes::new()
            .set_accessed(accessed)
            .set_modified(modified),
    )
    .unwrap();
    let first = file.metadata().unwrap();
    assert_eq!(first.accessed().unwrap(), accessed);
    assert_eq!(first.modified().unwrap(), modified);

    file.set_modified(UNIX_EPOCH).unwrap();
    file.set_times(FileTimes::default()).unwrap();
    let second = file.metadata().unwrap();
    assert_eq!(second.accessed().unwrap(), accessed);
    assert_eq!(second.modified().unwrap(), UNIX_EPOCH);

    let link = path.with_extension("link");
    symlink(&path, &link).unwrap();
    set_times(&link, FileTimes::new().set_modified(modified)).unwrap();
    let after = file.metadata().unwrap();
    assert_eq!(after.modified().unwrap(), modified);
    assert_eq!(after.accessed().unwrap(), accessed);
    set_times_nofollow(
        &link,
        FileTimes::new()
            .set_accessed(accessed)
            .set_modified(UNIX_EPOCH),
    )
    .unwrap();
    let link_metadata = symlink_metadata(&link).unwrap();
    assert_eq!(link_metadata.modified().unwrap(), UNIX_EPOCH);
    assert_eq!(link_metadata.accessed().unwrap(), accessed);
    assert_eq!(file.metadata().unwrap().modified().unwrap(), modified);

    #[cfg(target_os = "macos")]
    {
        use std::os::darwin::fs::FileTimesExt;
        let created = UNIX_EPOCH + Duration::from_secs(2_000_000);
        file.set_times(FileTimes::new().set_created(created))
            .unwrap();
        assert_eq!(file.metadata().unwrap().created().unwrap(), created);
        let later = created + Duration::from_secs(1);
        set_times(
            &link,
            std::os::macos::fs::FileTimesExt::set_created(FileTimes::new(), later),
        )
        .unwrap();
        assert_eq!(file.metadata().unwrap().created().unwrap(), later);
        assert_eq!(file.metadata().unwrap().modified().unwrap(), modified);
    }

    remove_file(link).unwrap();
    println!("timestamps match");
    remove_file(path).unwrap();
}
