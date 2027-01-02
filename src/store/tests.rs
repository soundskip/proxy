use super::*;

fn insert(store: &Store, index: u8) -> String {
    let id = format!("{index:064x}");
    drop(
        store
            .put(&id, |path| {
                fs::write(path, b"123456")?;
                Ok("audio/wav".into())
            })
            .unwrap(),
    );
    id
}

#[test]
fn reduced_age_expires_existing_objects_and_remains_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("cache"), 100, Duration::from_secs(3600)).unwrap();
    let id = insert(&store, 1);
    {
        let mut state = store.state().unwrap();
        let metadata = &mut state.entries.get_mut(&id).unwrap().metadata;
        metadata.created_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            - 600;
    }
    assert!(store.get(&id).unwrap().is_some());
    store
        .with_limits(100, Duration::from_secs(300), || Ok(()))
        .unwrap();
    assert_eq!(store.size().unwrap(), 0);
    assert!(store.get(&id).unwrap().is_none());
    assert_eq!(store.inner.max_age, Duration::from_secs(300));
    let fresh = insert(&store, 2);
    assert!(store.get(&fresh).unwrap().is_some());
}

#[test]
fn cloned_store_cannot_reconfigure_and_failed_commit_restores_limits() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("cache"), 100, Duration::from_secs(3600)).unwrap();
    let shared = store.clone();
    let mut called = false;
    assert!(matches!(
        store.with_limits(10, Duration::from_secs(300), || {
            called = true;
            Ok(())
        }),
        Err(Error::Unavailable)
    ));
    assert!(!called);
    drop(shared);
    let first = insert(&store, 1);
    let second = insert(&store, 2);
    assert!(
        store
            .with_limits(10, Duration::from_secs(300), || Err(Error::Io))
            .is_err()
    );
    assert_eq!(store.inner.max_bytes, 100);
    assert_eq!(store.inner.max_age, Duration::from_secs(3600));
    assert!(store.size().unwrap() <= 10);
    assert!(store.get(&first).unwrap().is_none() || store.get(&second).unwrap().is_none());
    insert(&store, 3);
    assert_eq!(store.size().unwrap(), 12);
}
