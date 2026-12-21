use super::*;
use crate::graphics_packs::tests::Installation;

const PROFILE: &str = "example";
const MANIFEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn identity(bytes: &[u8]) -> Identity {
    Identity {
        size: bytes.len() as u64,
        sha256: sha256(bytes),
    }
}

fn launch(active_sha256: &str) -> ManagedLaunch<'_> {
    ManagedLaunch {
        profile: PROFILE,
        manifest_sha256: MANIFEST,
        active_sha256,
    }
}

fn fixture() -> (Installation, String, Vec<u8>) {
    let root = Installation::new();
    let cache = root.0.join(CACHE);
    fs::create_dir_all(cache.join("original")).unwrap();
    fs::write(cache.join("switch.lock"), []).unwrap();
    fs::write(root.0.join("field.s3d"), b"active").unwrap();
    fs::write(cache.join("original/field.s3d"), b"stock!").unwrap();
    fs::write(root.0.join("field_obj.s3d"), b"regular").unwrap();
    let record = Record {
        schema: 1,
        profile: PROFILE.into(),
        manifest_sha256: MANIFEST.into(),
        selected_pack: Some("legacy".into()),
        files: vec![
            Row {
                path: "field.s3d".into(),
                stock: identity(b"stock!"),
                active: identity(b"active"),
            },
            Row {
                path: "field_obj.s3d".into(),
                stock: identity(b"regular"),
                active: identity(b"regular"),
            },
        ],
    };
    let pin = projection(&record).unwrap();
    let bytes = serde_json::to_vec_pretty(&record).unwrap();
    fs::write(cache.join("active.json"), &bytes).unwrap();
    (root, pin, bytes)
}

#[test]
fn verified_originals_apply_only_to_their_root_and_keep_the_switch_locked() {
    let (root, pin, bytes) = fixture();
    let digest = sha256(&bytes);
    let request = launch(&digest);
    let cache = root.0.join(CACHE);
    let writer = File::options()
        .read(true)
        .write(true)
        .open(cache.join("switch.lock"))
        .unwrap();
    writer.try_lock().unwrap();
    assert!(Stock::open(&root.0, &request, &[&pin]).is_err());
    writer.unlock().unwrap();
    let stock = Stock::open(&root.0, &request, &[&pin]).unwrap();
    assert!(writer.try_lock().is_err());
    let other = Installation::new();
    assert_eq!(stock.resolve(&other.0, "field.s3d"), None);
    assert_eq!(stock.resolve(&root.0, "field.eqg"), None);
    assert_eq!(
        stock.resolve(&root.0, "field_obj.s3d"),
        Some(root.0.join("field_obj.s3d"))
    );
    let path = stock.resolve(&root.0, "FIELD.s3d").unwrap();
    assert_eq!(fs::read(path).unwrap(), b"stock!");
    assert_eq!(fs::read(root.0.join("field.s3d")).unwrap(), b"active");
    drop(stock);
    writer.try_lock().unwrap();
}

#[test]
fn a_stale_handoff_journal_or_unreviewed_inventory_refuses_before_use() {
    let (root, pin, bytes) = fixture();
    let digest = sha256(&bytes);
    let request = launch(&digest);
    let cache = root.0.join(CACHE);
    assert!(Stock::open(&root.0, &request, &REVIEWED).is_err());
    for incorrect in [
        launch(&pin),
        ManagedLaunch {
            profile: "other",
            ..launch(&digest)
        },
        ManagedLaunch {
            manifest_sha256: "other",
            ..launch(&digest)
        },
    ] {
        assert!(Stock::open(&root.0, &incorrect, &[&pin]).is_err());
    }
    fs::write(cache.join("switch.json"), b"").unwrap();
    assert!(Stock::open(&root.0, &request, &[&pin]).is_err());
    fs::remove_file(cache.join("switch.json")).unwrap();
    let path = cache.join("active.json");
    let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    value["files"][0]["path"] = "../field.s3d".into();
    let altered = serde_json::to_vec(&value).unwrap();
    fs::write(&path, &altered).unwrap();
    assert!(Stock::open(&root.0, &launch(&sha256(&altered)), &[&pin]).is_err());
    let repeated = String::from_utf8(bytes)
        .unwrap()
        .replacen('{', r#"{"schema":1,"#, 1);
    fs::write(&path, &repeated).unwrap();
    assert!(Stock::open(&root.0, &launch(&sha256(repeated.as_bytes())), &[&pin]).is_err());
}

#[test]
fn no_substitution_survives_a_missing_or_modified_file() {
    for file in [
        "field.s3d",
        "field_obj.s3d",
        ".eq-launcher-graphics/original/field.s3d",
    ] {
        let (root, pin, bytes) = fixture();
        let digest = sha256(&bytes);
        let path = root.0.join(file);
        let mut data = fs::read(&path).unwrap();
        data[0] ^= 1;
        fs::write(&path, data).unwrap();
        assert!(Stock::open(&root.0, &launch(&digest), &[&pin]).is_err());
        fs::remove_file(&path).unwrap();
        assert!(Stock::open(&root.0, &launch(&digest), &[&pin]).is_err());
    }
}

#[test]
fn an_unrelated_manifest_change_still_needs_a_fresh_matching_handoff() {
    let (root, pin, bytes) = fixture();
    let mut record: Record = serde_json::from_slice(&bytes).unwrap();
    record.manifest_sha256 =
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into();
    let bytes = serde_json::to_vec(&record).unwrap();
    fs::write(root.0.join(CACHE).join("active.json"), &bytes).unwrap();
    let digest = sha256(&bytes);
    let mut request = launch(&digest);
    assert!(Stock::open(&root.0, &request, &[&pin]).is_err());
    request.manifest_sha256 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    assert!(Stock::open(&root.0, &request, &[&pin]).is_ok());
    record.files.pop();
    let bytes = serde_json::to_vec(&record).unwrap();
    fs::write(root.0.join(CACHE).join("active.json"), &bytes).unwrap();
    let shortened = sha256(&bytes);
    request.active_sha256 = &shortened;
    assert!(Stock::open(&root.0, &request, &[&pin]).is_err());
}
