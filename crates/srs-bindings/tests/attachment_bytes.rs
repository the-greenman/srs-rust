// Integration tests for get_attachment_bytes.
//
// Note: the WASM binding wrapper (SrsRepository::get_attachment_bytes) routes through
// js_sys::Uint8Array which is not meaningful on a native target. These tests validate
// the underlying service functions directly; the wasm32 build gate confirms the binding
// layer compiles and links correctly.

use srs_repository::attachment_service::{
    add_attachment, get_attachment_bytes, AddAttachmentInput, GetAttachmentBytesInput,
};
use srs_repository::error::RepositoryError;
use srs_repository::{archive_to_vec, FileStore};

fn filestore_with_repo(tmp: &std::path::Path) -> FileStore {
    std::fs::create_dir_all(tmp.join(".srs")).unwrap();
    std::fs::create_dir_all(tmp.join("package")).unwrap();
    std::fs::write(
        tmp.join("manifest.json"),
        serde_json::json!({"dataModelRevision": 2}).to_string(),
    )
    .unwrap();
    std::fs::write(
        tmp.join("package/package.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
            "id": "77ac48c9-3292-5d5a-a095-1b54e99a0ca7", "namespace": "com.test.attbytes",
            "name": "primary", "version": "1.0.0", "title": "primary",
            "description": "", "status": "active",
            "createdAt": "2026-01-01T00:00:00Z", "fields": [], "types": []
        })
        .to_string(),
    )
    .unwrap();
    srs_repository::rfc052_root_container_migration_service::ladder_fixture(tmp).unwrap();
    FileStore::new(tmp)
}

#[test]
fn get_attachment_bytes_roundtrip_via_archive() {
    use tempfile::TempDir;

    let tmp = TempDir::new().unwrap();
    let store = filestore_with_repo(tmp.path());

    const BYTES: &[u8] = b"\xca\xfe\xba\xbe wasm roundtrip content";

    // add_attachment writes the binary to disk and registers it in the index.
    let added = add_attachment(
        &store,
        AddAttachmentInput {
            enforce_policy: false,
            file_name: "brief.pdf".to_string(),
            content: BYTES.to_vec(),
            subdir: None,
            title: None,
            content_type: None,
        },
    )
    .expect("add_attachment should succeed");
    let doc_id = added.document_id.clone();

    // Pack to .srs archive bytes (mirrors what load_archive receives in WASM).
    let archive = archive_to_vec(&store).expect("pack archive");

    // Load archive into FileStore (mirrors the WASM load_archive path).
    let json_store = srs_repository::archive::archive_to_tree(std::io::Cursor::new(&archive))
        .expect("from_archive");

    // get_attachment_bytes must return the original bytes.
    let result = get_attachment_bytes(
        &json_store,
        GetAttachmentBytesInput {
            document_id: doc_id.clone(),
        },
    )
    .expect("get_attachment_bytes should succeed");

    assert_eq!(result.document_id, doc_id);
    assert_eq!(result.content_path, "brief.pdf");
    assert_eq!(result.bytes, BYTES);
}

#[test]
fn get_attachment_bytes_unknown_document_id() {
    // A .srsj store with no sourceDocumentIndex entries.
    let srsj = serde_json::json!({
        "srsj": "2",
        "manifest": {
            "repositoryId": "att-bytes-unknown",
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "dataModelRevision": 2
        },
        "data": {"package/package.json": package_json()}
    })
    .to_string();
    let store = ladder_open(&srsj).expect("load store");

    let err = get_attachment_bytes(
        &store,
        GetAttachmentBytesInput {
            document_id: "no-such-doc".to_string(),
        },
    )
    .expect_err("unknown documentId must return an error");

    assert!(
        matches!(err, RepositoryError::InvalidInput { .. }),
        "unknown documentId must be InvalidInput, got: {err:?}"
    );
}

#[test]
fn get_attachment_bytes_srsj_tombstone() {
    // A .srsj store with an index entry but no binary file stored.
    // The session has no such file, so the read is not-found (tombstone per RFC-017).
    let srsj = serde_json::json!({
        "srsj": "2",
        "manifest": {
            "repositoryId": "att-bytes-tombstone",
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "dataModelRevision": 2,
            "sourceDocumentsPath": "source-documents"
        },
        "data": {
            "package/package.json": package_json(),
            // RFC-038 [R15]: the sidecar file IS the tombstone marker — the
            // retired sourceDocumentIndex no longer registers documents.
            "source-documents/tombstone.pdf.meta.json": {
                "documentId": "c68f3761-9897-5bb9-b370-195a6a1bb7da",
                "contentPath": "tombstone.pdf",
                "contentType": "application/pdf",
                "createdAt": "2026-01-01T00:00:00Z"
            }
        }
    })
    .to_string();
    let store = ladder_open(&srsj).expect("load store");

    let err = get_attachment_bytes(
        &store,
        GetAttachmentBytesInput {
            document_id: "c68f3761-9897-5bb9-b370-195a6a1bb7da".to_string(),
        },
    )
    .expect_err("tombstone must return an error");

    assert!(
        err.is_not_found(),
        "tombstone must be not-found error, got: {err:?}"
    );
}

/// Fixtures authored below revision 10 are brought to it through the registry ladder
/// (RFC-052 [R7]) before they are opened.
fn ladder_open(
    srsj: &str,
) -> Result<srs_repository::FileStore, srs_repository::error::RepositoryError> {
    srs_repository::srsj::open_srsj(
        &srs_repository::rfc052_root_container_migration_service::ladder_srsj_fixture(srsj)?,
    )
}

/// The package a revision-10 corpus carries (the ladder reads it).
fn package_json() -> serde_json::Value {
    serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
        "id": "037583d9-192f-53af-8303-04bfd6820ac3", "namespace": "com.test", "name": "primary",
        "version": "1.0.0", "title": "primary", "description": "", "status": "active",
        "createdAt": "2026-01-01T00:00:00Z", "fields": [], "types": []
    })
}
