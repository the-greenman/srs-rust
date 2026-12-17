use srs_repository::attachment_service::{
    add_attachment, list_attachments, AddAttachmentInput, ListAttachmentsFilter,
};

fn srsj_empty() -> String {
    serde_json::json!({
        "srsj": "2",
        "manifest": {
            "repositoryId": "test-list-attachments-empty",
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "dataModelRevision": 2
        },
        "data": {"package/package.json": package_json()}
    })
    .to_string()
}

fn srsj_with_indexed_entry() -> String {
    serde_json::json!({
        "srsj": "2",
        "manifest": {
            "repositoryId": "test-list-attachments-indexed",
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "dataModelRevision": 2,
            "sourceDocumentsPath": "source-documents"
        },
        "data": {
            "package/package.json": package_json(),
            "source-documents/brief.pdf": "pdf-content-placeholder",
            "source-documents/brief.meta.json": {
                "documentId": "7917246d-7e7f-5a88-820a-343d0b76e42c",
                "contentPath": "brief.pdf",
                "contentType": "application/pdf",
                "title": "Board Brief",
                "createdAt": "2026-01-01T00:00:00Z"
            }
        }
    })
    .to_string()
}

fn srsj_with_unindexed_file() -> String {
    serde_json::json!({
        "srsj": "2",
        "manifest": {
            "repositoryId": "test-list-attachments-unindexed",
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "dataModelRevision": 2
        },
        "data": {
            "package/package.json": package_json(),
            "source-documents/orphan.pdf": "orphan-content-placeholder"
        }
    })
    .to_string()
}

#[test]
fn binding_list_attachments_empty_repo() {
    let store = ladder_open(&srsj_empty()).expect("load store");
    let result =
        list_attachments(&store, ListAttachmentsFilter::default()).expect("list_attachments ok");
    assert!(
        result.entries.is_empty(),
        "empty repo must yield no entries"
    );
    assert_eq!(
        result.source_documents_path, "source-documents",
        "default source_documents_path must be 'source-documents'"
    );
}

#[test]
fn binding_list_attachments_with_indexed_entry() {
    let store = ladder_open(&srsj_with_indexed_entry()).expect("load store");
    let result =
        list_attachments(&store, ListAttachmentsFilter::default()).expect("list_attachments ok");
    // One content file (brief.pdf); .meta.json sidecar is filtered out by the service.
    assert_eq!(result.entries.len(), 1, "only content file must appear");
    let entry = &result.entries[0];
    assert_eq!(entry.path, "brief.pdf");
    assert_eq!(entry.document_id.as_deref(), Some("7917246d-7e7f-5a88-820a-343d0b76e42c"));
    assert_eq!(entry.title.as_deref(), Some("Board Brief"));
    // RFC-038 [R25]: the retired sourceDocumentIndex was the checksums' only
    // carrier; sidecar-driven listing reports None.
    assert!(entry.content_checksum.is_none());
    assert!(entry.sidecar_checksum.is_none());
}

#[test]
fn binding_list_attachments_unindexed_file_appears_path_only() {
    let store = ladder_open(&srsj_with_unindexed_file()).expect("load store");
    let result =
        list_attachments(&store, ListAttachmentsFilter::default()).expect("list_attachments ok");
    assert_eq!(result.entries.len(), 1, "unindexed file must still appear");
    let entry = &result.entries[0];
    assert_eq!(entry.path, "orphan.pdf");
    assert!(
        entry.document_id.is_none(),
        "unindexed file must have no documentId"
    );
    assert!(entry.title.is_none(), "unindexed file must have no title");
    assert!(
        entry.content_checksum.is_none(),
        "unindexed file must have no checksum"
    );
}

#[test]
fn binding_list_attachments_size_bytes_from_binary_content() {
    // Start from an empty store so data and binary_files maps stay disjoint (ADR-031).
    // Calling save_binary_file on a path already in data would violate the disjointness
    // invariant and cause list_files_recursive to return the path twice. Note: add_attachment
    // also guards at the manifest level (rejects duplicate content_path in sourceDocumentIndex),
    // but the store-level invariant must hold regardless.
    let store = ladder_open(&srsj_empty()).expect("load store");
    add_attachment(
        &store,
        AddAttachmentInput {
            enforce_policy: false,
            file_name: "brief.pdf".to_string(),
            content: b"PDF bytes".to_vec(),
            subdir: None,
            title: Some("Board Brief".to_string()),
            content_type: None,
        },
    )
    .expect("add_attachment must succeed");

    let result =
        list_attachments(&store, ListAttachmentsFilter::default()).expect("list_attachments ok");
    assert_eq!(result.entries.len(), 1, "one content file");
    let entry = &result.entries[0];
    assert_eq!(
        entry.size_bytes,
        Some(9),
        "size_bytes must reflect binary content length (b\"PDF bytes\" = 9)"
    );
    // Verify serde rename: the field appears as sizeBytes in JSON output
    let json = serde_json::to_value(&result).expect("ListAttachmentsResult must serialise");
    assert_eq!(
        json["entries"][0]["sizeBytes"].as_u64(),
        Some(9),
        "sizeBytes must appear in JSON when present"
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
