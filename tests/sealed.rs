//! Sealed snapshots and the recovery drill. Synthetic history only.
use ragbaz_mneme::{archive, sealed, store::Store};
use serde_json::json;
use std::{fs, path::Path};

fn seeded(dir: &Path) -> Store {
    let store = Store::new(dir.join("index.sqlite"));
    store.init().unwrap();
    store.source("fixture", "2.test").unwrap();
    // Enough text for several 64 KiB chunks.
    for n in 0..40 {
        let session = json!({"id": format!("ses_{n}"), "projectID": "p", "title": format!("Synthetic session {n}"),
            "location": {"directory": "/synthetic"}, "time": {"created": n * 1000, "updated": n * 1000 + 1},
            "model": {"id": "m"}, "agent": "build", "cost": 0.0, "tokens": {"input": 0, "output": 0}});
        let messages: Vec<_> = (0..6).map(|m| json!({"id": format!("msg_{n}_{m}"), "type": "user",
            "time": {"created": n * 1000 + m}, "text": format!("synthetic message {n}/{m} {}", "lorem ipsum ".repeat(120))})).collect();
        store
            .ingest(
                "fixture",
                &session,
                &messages,
                &[json!({"type": "log.synced", "seq": n})],
            )
            .unwrap();
    }
    store.health("fixture", None).unwrap();
    store
}

fn key(dir: &Path, name: &str) -> (std::path::PathBuf, String) {
    let path = dir.join(name);
    let info = sealed::keygen(&path).unwrap();
    (path, info["public_key"].as_str().unwrap().to_owned())
}

fn sealed_snapshot(dir: &Path, store: &Store, public: &str) -> std::path::PathBuf {
    let plain = dir.join("plain.sqlite");
    let manifest = archive::create(store, &plain).unwrap();
    let out = dir.join("snapshot.sealed");
    sealed::seal(&plain, &manifest, public, &out).unwrap();
    fs::remove_file(plain).unwrap();
    out
}

#[test]
fn seal_open_restore_and_drill() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let (identity, public) = key(dir.path(), "identity");
    let file = sealed_snapshot(dir.path(), &store, &public);
    assert!(
        fs::metadata(&file).unwrap().len() > 3 * 64 * 1024,
        "multi-chunk"
    );
    let bytes = fs::read(&file).unwrap();
    assert!(
        !bytes.windows(17).any(|w| w == b"synthetic message"),
        "no plaintext in the sealed file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&identity).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let header = sealed::header(&file).unwrap();
    assert_eq!(header["snapshot"]["counts"]["sessions"], 40);

    let opened = dir.path().join("opened.sqlite");
    let result = sealed::open(&file, &identity, &opened).unwrap();
    assert_eq!(result["snapshot"]["sha256"], header["snapshot"]["sha256"]);
    let report = sealed::drill(&file, &identity).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["restored"]["counts"]["messages"], 240);
    assert_eq!(report["restored"]["queryable"], true);
}

#[test]
fn wrong_key_tampering_truncation_and_extension_all_fail() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let (identity, public) = key(dir.path(), "identity");
    let (other, _) = key(dir.path(), "other");
    let file = sealed_snapshot(dir.path(), &store, &public);
    let original = fs::read(&file).unwrap();
    let header_len = original.iter().position(|b| *b == b'\n').unwrap() + 1;
    let n = std::sync::atomic::AtomicUsize::new(0);
    let attempt = |bytes: &[u8], id: &Path| -> String {
        let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let candidate = dir.path().join(format!("candidate-{i}"));
        fs::write(&candidate, bytes).unwrap();
        let out = dir.path().join(format!("out-{i}"));
        let err = sealed::open(&candidate, id, &out).unwrap_err();
        assert!(!out.exists(), "no partial plaintext is left behind");
        format!("{err:#}")
    };
    assert!(attempt(&original, &other).contains("different key"));
    // A header edit (here the claimed generation) breaks every chunk's AAD.
    let text = String::from_utf8_lossy(&original[..header_len])
        .replace("\"generation\":", "\"generation\":1");
    let mut edited = text.into_bytes();
    edited.extend_from_slice(&original[header_len..]);
    assert!(attempt(&edited, &identity).contains("authentication"));
    let chunk = 64 * 1024 + 16;
    // Truncated to a chunk boundary: the new last chunk was not sealed as last.
    assert!(attempt(&original[..header_len + chunk], &identity).contains("authentication"));
    // Extended by a copied chunk.
    let mut longer = original.clone();
    longer.extend_from_slice(&original[header_len..header_len + chunk]);
    assert!(attempt(&longer, &identity).contains("authentication"));
    // Two chunks swapped.
    let mut swapped = original.clone();
    let (a, b) = (header_len, header_len + chunk);
    let first = original[a..a + chunk].to_vec();
    swapped[a..a + chunk].copy_from_slice(&original[b..b + chunk]);
    swapped[b..b + chunk].copy_from_slice(&first);
    assert!(attempt(&swapped, &identity).contains("authentication"));
    // A flipped ciphertext bit.
    let mut flipped = original.clone();
    flipped[header_len + 100] ^= 1;
    assert!(attempt(&flipped, &identity).contains("authentication"));
}

#[test]
fn identity_must_be_owner_only_and_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let (identity, _) = key(dir.path(), "identity");
    assert!(
        sealed::keygen(&identity).is_err(),
        "keygen never overwrites"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let store = seeded(dir.path());
        let (_, public) = key(dir.path(), "second");
        let file = sealed_snapshot(dir.path(), &store, &public);
        fs::set_permissions(&identity, fs::Permissions::from_mode(0o644)).unwrap();
        let err = sealed::open(&file, &identity, &dir.path().join("x")).unwrap_err();
        assert!(format!("{err:#}").contains("owner-only"));
    }
}
