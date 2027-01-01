use sha2::{Digest, Sha256};
use soundskip_proxy::store::{Artifact, Error, Store};
use std::fs;
use std::path::Path;
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

const AGE: Duration = Duration::from_secs(3600);

fn private_tempdir() -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir().unwrap()
}

fn id(n: u64) -> String {
    format!("{n:064x}")
}

fn put(store: &Store, n: u64, bytes: &[u8]) -> Artifact {
    store
        .put(&id(n), |path| {
            assert!(!path.exists());
            fs::write(path, bytes)?;
            Ok("audio/wav".into())
        })
        .unwrap()
}

fn stages(root: &Path) -> usize {
    fs::read_dir(root)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".stage-")
        })
        .count()
}

#[test]
fn immutable_publication_and_recovery() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 100, AGE).unwrap();
    let artifact = put(&store, 1, b"synthetic original");
    assert_eq!(artifact.bytes, 18);
    assert_eq!(artifact.mime, "audio/wav");
    assert_eq!(
        artifact.digest,
        Sha256::digest(b"synthetic original")
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    assert_eq!(fs::read(&artifact.path).unwrap(), b"synthetic original");
    assert!(
        fs::metadata(&artifact.path)
            .unwrap()
            .permissions()
            .readonly()
    );
    let unchanged = store
        .put(&id(1), |_| {
            panic!("existing immutable key must not run callback")
        })
        .unwrap();
    assert_eq!(unchanged.digest, artifact.digest);
    assert_eq!(store.size().unwrap(), 18);
    assert_eq!(stages(root.path()), 0);
    drop(unchanged);
    drop(artifact);
    drop(store);
    let store = Store::open(root.path(), 100, AGE).unwrap();
    let recovered = store.get(&id(1)).unwrap().unwrap();
    assert_eq!(fs::read(&recovered.path).unwrap(), b"synthetic original");
    assert_eq!(store.size().unwrap(), 18);
}

#[test]
fn reject_paths_and_sanitize_errors() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 100, AGE).unwrap();
    for invalid in [
        "",
        "../secret",
        "/secret",
        "ABCDEF",
        &"A".repeat(64),
        &"g".repeat(64),
        &"0".repeat(65),
    ] {
        assert!(matches!(store.get(invalid), Err(Error::InvalidId)));
        assert!(matches!(
            store.put(invalid, |_| panic!()),
            Err(Error::InvalidId)
        ));
    }
    assert!(matches!(
        store.put(&id(1), |_| Err(Error::Unavailable)),
        Err(Error::Unavailable)
    ));
    assert!(matches!(
        store.put(&id(1), |p| {
            fs::write(p, b"ok")?;
            Ok("audio/wav\r\nSecret: value".into())
        }),
        Err(Error::Unavailable)
    ));
    assert_eq!(stages(root.path()), 0);
    assert_eq!(store.size().unwrap(), 0);
    let error: Error = std::io::Error::other("secret URL and credential").into();
    assert_eq!(format!("{error}: {error:?}"), "cache I/O failed: Io");
    assert!(matches!(
        Store::open(&root.path().join("another"), 0, AGE),
        Err(Error::InvalidConfiguration)
    ));
}

#[test]
fn callback_output_is_copied_into_an_isolated_blob() {
    let root = private_tempdir();
    let source = root.path().join("source");
    fs::write(&source, b"original").unwrap();
    let cache = root.path().join("cache");
    let store = Store::open(&cache, 100, AGE).unwrap();
    let artifact = store
        .put(&id(1), |path| {
            fs::hard_link(&source, path)?;
            Ok("application/octet-stream".into())
        })
        .unwrap();
    fs::write(&source, b"changed!").unwrap();
    assert_eq!(fs::read(&artifact.path).unwrap(), b"original");
}

#[test]
fn failed_or_oversized_writes_leave_no_publication() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 4, AGE).unwrap();
    let retained = put(&store, 1, b"1234");
    assert!(matches!(
        store.put(&id(2), |p| {
            fs::write(p, b"12345")?;
            Ok("audio/wav".into())
        }),
        Err(Error::Capacity)
    ));
    assert!(store.get(&id(2)).unwrap().is_none());
    assert_eq!(store.size().unwrap(), 4);
    assert_eq!(fs::read(retained.path.clone()).unwrap(), b"1234");
    assert_eq!(stages(root.path()), 0);
    assert!(matches!(
        store.put(&id(2), |_| Ok("audio/wav".into())),
        Err(Error::Io)
    ));
    assert_eq!(stages(root.path()), 0);
}

#[test]
fn leases_pin_objects_and_capacity_refusal_is_non_destructive() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 6, AGE).unwrap();
    let a = put(&store, 1, b"aaa");
    let b = put(&store, 2, b"bbb");
    assert!(matches!(
        store.put(&id(3), |p| {
            fs::write(p, b"cccc")?;
            Ok("audio/wav".into())
        }),
        Err(Error::Capacity)
    ));
    assert!(a.path.exists() && b.path.exists());
    drop(a);
    // Reclaiming only the unleased object would still be insufficient.
    assert!(matches!(
        store.put(&id(3), |p| {
            fs::write(p, b"cccc")?;
            Ok("audio/wav".into())
        }),
        Err(Error::Capacity)
    ));
    assert!(store.get(&id(1)).unwrap().is_some());
    drop(b);
    let c = put(&store, 3, b"cccc");
    assert_eq!(store.size().unwrap(), 4);
    assert_eq!(fs::read(&c.path).unwrap(), b"cccc");
    assert!(store.get(&id(1)).unwrap().is_none());
    assert!(store.get(&id(2)).unwrap().is_none());
    assert!(matches!(
        store.put(&id(1), |_| panic!("retired IDs cannot alias new bytes")),
        Err(Error::Unavailable)
    ));
    drop(c);
    drop(store);
    let store = Store::open(root.path(), 6, AGE).unwrap();
    assert!(matches!(
        store.put(&id(1), |_| panic!()),
        Err(Error::Unavailable)
    ));
}

#[test]
fn expiry_is_fixed_and_leases_survive_pruning() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 100, Duration::ZERO).unwrap();
    let a = put(&store, 1, b"synthetic");
    let b = a.clone();
    assert!(store.get(&id(1)).unwrap().is_none());
    store.prune().unwrap();
    assert!(a.path.exists());
    drop(a);
    store.prune().unwrap();
    assert!(b.path.exists());
    let path = b.path.clone();
    drop(b);
    store.prune().unwrap();
    assert!(!path.exists());
    assert_eq!(store.size().unwrap(), 0);
    assert!(matches!(
        store.put(&id(1), |_| panic!()),
        Err(Error::Unavailable)
    ));
}

#[test]
fn opening_with_smaller_budget_safely_evicts() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 100, AGE).unwrap();
    drop(put(&store, 1, b"0123456789"));
    drop(store);
    let store = Store::open(root.path(), 4, AGE).unwrap();
    assert!(store.get(&id(1)).unwrap().is_none());
    assert_eq!(store.size().unwrap(), 0);
    assert!(matches!(
        store.put(&id(1), |_| panic!()),
        Err(Error::Unavailable)
    ));
}

#[test]
fn concurrent_put_returns_one_frozen_representation() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 100, AGE).unwrap();
    let barrier = Arc::new(Barrier::new(8));
    let calls = Arc::new(AtomicUsize::new(0));
    let handles: Vec<_> = (0..8)
        .map(|n| {
            let store = store.clone();
            let barrier = Arc::clone(&barrier);
            let calls = Arc::clone(&calls);
            std::thread::spawn(move || {
                barrier.wait();
                store
                    .put(&id(1), |path| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        fs::write(path, [n])?;
                        Ok("audio/wav".into())
                    })
                    .unwrap()
            })
        })
        .collect();
    let artifacts: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(artifacts.iter().all(|a| a.digest == artifacts[0].digest));
    assert_eq!(store.size().unwrap(), 1);
}

#[test]
fn reads_remain_available_during_staging() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 100, AGE).unwrap();
    let original = put(&store, 1, b"original");
    let other = store.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        other
            .put(&id(2), |p| {
                tx.send(()).unwrap();
                wait.recv().unwrap();
                fs::write(p, b"new")?;
                Ok("audio/wav".into())
            })
            .unwrap()
    });
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(store.get(&id(1)).unwrap().unwrap().digest, original.digest);
    store.prune().unwrap();
    release.send(()).unwrap();
    drop(writer.join().unwrap());
}

#[test]
fn process_lock_probe() {
    if let Some(path) = std::env::var_os("SOUNDSKIP_CACHE_LOCK_PROBE") {
        assert!(matches!(
            Store::open(Path::new(&path), 100, AGE),
            Err(Error::Locked)
        ));
    }
}

#[test]
fn process_lock_and_artifact_lifetime() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 100, AGE).unwrap();
    assert!(matches!(
        Store::open(root.path(), 100, AGE),
        Err(Error::Locked)
    ));
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "process_lock_probe", "--nocapture"])
        .env("SOUNDSKIP_CACHE_LOCK_PROBE", root.path())
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let artifact = put(&store, 1, b"original");
    drop(store);
    assert!(matches!(
        Store::open(root.path(), 100, AGE),
        Err(Error::Locked)
    ));
    drop(artifact);
    let _reopened = Store::open(root.path(), 100, AGE).unwrap();
}

#[test]
fn recover_orphan_staging_and_committed_tombstone() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 100, AGE).unwrap();
    drop(put(&store, 1, b"original"));
    drop(store);
    let stage = root.path().join(".stage-orphan");
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("partial"), b"incomplete").unwrap();
    let gone = root.path().join(format!("{}.gone", id(1)));
    let file = fs::File::create(&gone).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    drop(file);
    let store = Store::open(root.path(), 100, AGE).unwrap();
    assert!(!stage.exists());
    assert!(!root.path().join(id(1)).exists());
    assert_eq!(store.size().unwrap(), 0);
    assert!(store.get(&id(1)).unwrap().is_none());
    assert!(matches!(
        store.put(&id(1), |_| panic!()),
        Err(Error::Unavailable)
    ));
}

#[test]
fn process_crash_probe() {
    let Some(path) = std::env::var_os("SOUNDSKIP_CACHE_CRASH_PROBE") else {
        return;
    };
    let store = Store::open(Path::new(&path), 100, AGE).unwrap();
    if std::env::var("SOUNDSKIP_CACHE_CRASH_MODE").unwrap() == "staging" {
        let _ = store.put(&id(1), |input| {
            fs::write(input, b"incomplete")?;
            std::process::exit(0);
        });
        panic!("callback did not exit");
    }
    let _artifact = put(&store, 1, b"committed");
    std::process::exit(0);
}

#[test]
fn process_exit_recovers_staging_and_publication() {
    for mode in ["staging", "published"] {
        let root = private_tempdir();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "process_crash_probe", "--nocapture"])
            .env("SOUNDSKIP_CACHE_CRASH_PROBE", root.path())
            .env("SOUNDSKIP_CACHE_CRASH_MODE", mode)
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        assert_eq!(stages(root.path()), usize::from(mode == "staging"));
        let store = Store::open(root.path(), 100, AGE).unwrap();
        assert_eq!(stages(root.path()), 0);
        let artifact = store.get(&id(1)).unwrap();
        if mode == "published" {
            assert_eq!(fs::read(artifact.unwrap().path).unwrap(), b"committed");
        } else {
            assert!(artifact.is_none());
            drop(put(&store, 1, b"retry"));
        }
    }
}

#[test]
fn empty_artifacts_are_bounded_and_range_unsatisfiable() {
    let root = private_tempdir();
    let store = Store::open(root.path(), 100, AGE).unwrap();
    let artifact = put(&store, 1, b"");
    assert_eq!(artifact.bytes, 0);
    assert_eq!(store.size().unwrap(), 0);
    let etag = format!("\"{}\"", artifact.digest);
    assert_eq!(
        soundskip_proxy::range::select(artifact.bytes, Some("bytes=0-"), Some(&etag), &etag),
        soundskip_proxy::range::Selection::Unsatisfiable
    );
}

#[test]
fn refuses_non_cache_directory_without_deleting_data() {
    let root = private_tempdir();
    let unrelated = root.path().join("unrelated");
    fs::write(&unrelated, b"preserve").unwrap();
    assert!(matches!(
        Store::open(root.path(), 100, AGE),
        Err(Error::InvalidConfiguration)
    ));
    assert_eq!(fs::read(unrelated).unwrap(), b"preserve");
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_and_unsafe_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = private_tempdir();
    let cache = root.path().join("cache");
    let store = Store::open(&cache, 100, AGE).unwrap();
    assert_eq!(
        fs::metadata(&cache).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let target = root.path().join("target");
    fs::write(&target, b"private").unwrap();
    assert!(matches!(
        store.put(&id(1), |p| {
            symlink(&target, p)?;
            Ok("audio/wav".into())
        }),
        Err(Error::Unavailable)
    ));
    drop(store);
    let alias = root.path().join("alias");
    symlink(&cache, &alias).unwrap();
    assert!(matches!(
        Store::open(&alias, 100, AGE),
        Err(Error::InvalidConfiguration)
    ));
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        Store::open(&cache, 100, AGE),
        Err(Error::InvalidConfiguration)
    ));
}

#[cfg(unix)]
#[test]
fn corrupted_content_cannot_be_recovered_as_trusted() {
    use std::os::unix::fs::PermissionsExt;
    let root = private_tempdir();
    let store = Store::open(root.path(), 100, AGE).unwrap();
    let artifact = put(&store, 1, b"original");
    let path = artifact.path.clone();
    drop(artifact);
    drop(store);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&path, b"modified").unwrap();
    assert!(matches!(
        Store::open(root.path(), 100, AGE),
        Err(Error::Corrupt)
    ));
}
