use crate::attachment_service::{
    resolve_composition_attachments, ResolveCompositionAttachmentsInput,
};
use crate::error::RepositoryError;
use crate::render_service::{render_composition, RenderCompositionOptions};
use crate::store::RepositoryStore;
use std::collections::HashSet;
use std::io::{Seek, Write};
use zip::write::SimpleFileOptions;

pub struct ExportBundleInput {
    pub instance_id: String,
    pub view_id: String,
    pub format: Option<String>,
}

pub struct ExportBundleMetadata {
    pub rendered_filename: String,
    pub attachment_count: usize,
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057,
    /// srs-rust#1339); the text list is unchanged until srs-rust#1496.
    pub diagnostics_structured: Vec<crate::diagnostic::Diagnostic>,
}

pub fn export_record_bundle(
    store: &dyn RepositoryStore,
    input: ExportBundleInput,
    writer: impl Write + Seek,
) -> Result<ExportBundleMetadata, RepositoryError> {
    let render_result = render_composition(RenderCompositionOptions {
        store,
        view_id: &input.view_id,
        format: input.format.as_deref(),
        theme_variant: None,
        container_id: None,
        instance_id_filter: Some(&input.instance_id),
        exclude_instance_ids: &[],
        section: None,
        emit_ids: false,
    })?;

    let attach_result = resolve_composition_attachments(
        store,
        ResolveCompositionAttachmentsInput {
            instance_ids: vec![input.instance_id.clone()],
        },
    )?;

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    entries.push((
        "decision.md".to_string(),
        render_result.rendered.into_bytes(),
    ));

    let mut used_keys: HashSet<String> = HashSet::new();
    used_keys.insert("decision.md".to_string());

    for record in &attach_result.records {
        for attachment in &record.attachments {
            let Some(content_path) = &attachment.content_path else {
                continue;
            };
            let basename = content_path
                .rsplit('/')
                .next()
                .unwrap_or(content_path.as_str());
            let candidate_key = format!("attachments/{}", basename);
            let entry_key = if used_keys.contains(&candidate_key) {
                // Two attachments share a basename: keep the bundle flat by
                // appending the first 8 chars of the document ID as a suffix.
                let id_prefix = &attachment.document_id[..8.min(attachment.document_id.len())];
                format!("attachments/{}_{}", basename, id_prefix)
            } else {
                candidate_key
            };
            used_keys.insert(entry_key.clone());
            let full_path = format!("{}/{}", attach_result.source_documents_path, content_path);
            let bytes = store.load_binary_file(&full_path)?;
            entries.push((entry_key, bytes));
        }
    }

    let attachment_count = entries.len().saturating_sub(1);

    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut zip = zip::ZipWriter::new(writer);
    for (path, bytes) in &entries {
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default());
        zip.start_file(path, options)
            .map_err(|e| RepositoryError::InvalidExportBundle {
                message: format!("failed to start ZIP entry '{}': {}", path, e),
            })?;
        zip.write_all(bytes)
            .map_err(|e| RepositoryError::InvalidExportBundle {
                message: format!("failed to write ZIP entry '{}': {}", path, e),
            })?;
    }
    zip.finish()
        .map_err(|e| RepositoryError::InvalidExportBundle {
            message: format!("failed to finalize ZIP: {}", e),
        })?;

    Ok(ExportBundleMetadata {
        rendered_filename: "decision.md".to_string(),
        attachment_count,
        diagnostics: render_result.diagnostics,
        diagnostics_structured: render_result.diagnostics_structured,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachment_service::{link_attachment, LinkAttachmentInput};
    use crate::manifest::Manifest;
    use crate::package::Package;
    use crate::store::memory::MemoryStore;
    use srs_core::types::view::{
        Composition, DocumentSection, EmptyBehavior, ExportConfig, SectionSource,
    };
    use std::io::Cursor;
    use std::path::PathBuf;
    use zip::ZipArchive;

    /// Build a minimal Package with a Composition for export tests.
    /// Uses a DiscoveryQuery section with a non-existent type — produces an
    /// empty rendered output (section hidden per EmptyBehavior::Hide) without erroring.
    fn minimal_package_with_view(view_id: &str) -> Package {
        let doc_view = Composition {
            schema: None,
            ai_guidance: None,
            lineage: None,
            provenance: None,
            updated_at: None,
            composite_renderers: None,
            id: view_id.to_string(),
            namespace: "test".to_string(),
            name: "export-test-view".to_string(),
            version: 1,
            description: "Minimal test view".to_string(),
            container_type: None,
            root_type_refs: None,
            sections: vec![DocumentSection {
                composite_renderers: None,
                section_id: "content".to_string(),
                title: None,
                description: None,
                order: 0,
                source: SectionSource::DiscoveryQuery {
                    query: srs_core::types::discovery::DiscoveryQuery {
                        type_namespace: Some("test".to_string()),
                        type_name: Some("placeholder".to_string()),
                        ..Default::default()
                    },
                    container_ids: None,
                    container_scope: None,
                },
                render_view_id: None,
                type_dispatch: None,
                title_field_id: None,
                ordering: None,
                required: None,
                empty_behavior: Some(EmptyBehavior::Hide),
                relations_presentation: None,
            }],
            navigation_links: None,
            export_config: Some(ExportConfig {
                format: Some("markdown".to_string()),
                preamble: None,
                omit_empty_fields: None,
            }),
            depth_offset: None,
            theme_ref: None,
            theme_variants: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };
        Package {
            id: "31e62964-d37a-589f-aeee-af3a66522368".to_string(),
            namespace: "com.test".to_string(),
            name: "test".to_string(),
            version: "1.0.0".to_string(),
            fields: vec![],
            record_types: vec![],
            relation_type_definitions: vec![],
            views: vec![],
            compositions: vec![doc_view],
            themes: vec![],
            blueprints: vec![],
            protocols: vec![],
            root: PathBuf::from("/memory"),
            package_dependencies: vec![],
            vocabularies: vec![],
            lifecycles: vec![],
        }
    }

    #[test]
    fn test_export_bundle_no_attachments() {
        let instance_id = "test-noatt-0000-4000-8000-000000000002".to_string();
        let view_id = "view-noatt-0000-4000-8000-000000000002".to_string();

        let manifest = Manifest {
            ..Manifest::default()
        };
        let package = minimal_package_with_view(&view_id);
        let store = MemoryStore::new(manifest, package);
        store
            .save_instance_json(
                &format!("records/tier-2/dec-{}.json", &instance_id[..8]),
                &serde_json::json!({
                    "instanceId": instance_id,
                    "typeId": "type-dec-001",
                    "typeVersion": 1,
                    "typeNamespace": "com.test",
                    "typeName": "decision",
                    "fieldValues": {}
                }),
            )
            .unwrap();

        let mut buf = Cursor::new(Vec::new());
        let meta = export_record_bundle(
            &store,
            ExportBundleInput {
                instance_id: instance_id.clone(),
                view_id: view_id.clone(),
                format: None,
            },
            &mut buf,
        )
        .expect("export_record_bundle should succeed with no attachments");

        assert_eq!(meta.rendered_filename, "decision.md");
        assert_eq!(meta.attachment_count, 0);

        buf.set_position(0);
        let mut zip = ZipArchive::new(buf).expect("should be a valid zip");
        assert_eq!(zip.len(), 1);
        let entry_name = zip.by_index(0).unwrap().name().to_string();
        assert_eq!(entry_name, "decision.md");
    }

    #[test]
    fn test_export_bundle_with_attachments() {
        let instance_id = "aaaa0101-0000-4000-8000-000000000003".to_string();
        let view_id = "view-att01-0000-4000-8000-000000000003".to_string();
        let doc_id = "db8d0994-ca1a-5ca8-a41c-6fea77ddf92d";
        let content_path = "report.pdf";
        let pdf_bytes: &[u8] = b"fake pdf content";

        let package = minimal_package_with_view(&view_id);
        let store = MemoryStore::new(Manifest::default(), package);
        store
            .save_instance_json(
                &format!("records/tier-2/dec-{}.json", &instance_id[..8]),
                &serde_json::json!({
                    "instanceId": instance_id,
                    "typeId": "type-dec-001",
                    "typeVersion": 1,
                    "typeNamespace": "com.test",
                    "typeName": "decision",
                    "fieldValues": {}
                }),
            )
            .unwrap();
        // RFC-038 [R25]: the sidecar itself is the document's identity — no
        // manifest.sourceDocumentIndex.
        store
            .save_instance_json(
                "source-documents/report.meta.json",
                &serde_json::json!({
                    "documentId": doc_id,
                    "contentPath": content_path,
                    "contentType": "application/pdf",
                    "createdAt": "2026-01-01T00:00:00Z",
                    "title": "Report"
                }),
            )
            .unwrap();
        link_attachment(
            &store,
            LinkAttachmentInput {
                instance_id: instance_id.clone(),
                document_id: doc_id.to_string(),
            },
        )
        .unwrap();
        store
            .save_binary_file(&format!("source-documents/{}", content_path), pdf_bytes)
            .unwrap();

        let mut buf = Cursor::new(Vec::new());
        let meta = export_record_bundle(
            &store,
            ExportBundleInput {
                instance_id: instance_id.clone(),
                view_id: view_id.clone(),
                format: None,
            },
            &mut buf,
        )
        .expect("export_record_bundle should succeed with one attachment");

        assert_eq!(meta.rendered_filename, "decision.md");
        assert_eq!(meta.attachment_count, 1);

        buf.set_position(0);
        let mut zip = ZipArchive::new(buf).expect("should be a valid zip");
        assert_eq!(
            zip.len(),
            2,
            "ZIP should contain decision.md + one attachment"
        );

        let names: Vec<String> = (0..zip.len())
            .map(|i| zip.by_index(i).unwrap().name().to_string())
            .collect();
        assert!(names.contains(&"decision.md".to_string()));
        assert!(names.contains(&"attachments/report.pdf".to_string()));

        let mut entry = zip.by_name("attachments/report.pdf").unwrap();
        let mut content = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut content).unwrap();
        assert_eq!(
            content, pdf_bytes,
            "attachment bytes must match source bytes"
        );
    }

    #[test]
    fn test_export_bundle_cross_store_roundtrip() {
        use tempfile::NamedTempFile;

        let instance_id = "aaaa5701-0000-4000-8000-000000000004".to_string();
        let view_id = "view-xst01-0000-4000-8000-000000000004".to_string();
        let doc_id = "649d74e2-a97a-59ca-979e-6054cb693953";
        let content_path = "evidence.pdf";
        let pdf_bytes: &[u8] = b"cross-store evidence bytes";

        let package = minimal_package_with_view(&view_id);
        let store = MemoryStore::new(Manifest::default(), package);
        store
            .save_instance_json(
                &format!("records/tier-2/dec-{}.json", &instance_id[..8]),
                &serde_json::json!({
                    "instanceId": instance_id,
                    "typeId": "type-dec-001",
                    "typeVersion": 1,
                    "typeNamespace": "com.test",
                    "typeName": "decision",
                    "fieldValues": {}
                }),
            )
            .unwrap();
        // RFC-038 [R25]: the sidecar itself is the document's identity — no
        // manifest.sourceDocumentIndex.
        store
            .save_instance_json(
                "source-documents/evidence.meta.json",
                &serde_json::json!({
                    "documentId": doc_id,
                    "contentPath": content_path,
                    "contentType": "application/pdf",
                    "createdAt": "2026-01-01T00:00:00Z",
                    "title": "Evidence"
                }),
            )
            .unwrap();
        link_attachment(
            &store,
            LinkAttachmentInput {
                instance_id: instance_id.clone(),
                document_id: doc_id.to_string(),
            },
        )
        .unwrap();
        store
            .save_binary_file(&format!("source-documents/{}", content_path), pdf_bytes)
            .unwrap();

        // Pack to a real temp file (File implements Write + Seek — cross-store requirement)
        let mut tmp = NamedTempFile::new().expect("create temp file");
        export_record_bundle(
            &store,
            ExportBundleInput {
                instance_id: instance_id.clone(),
                view_id: view_id.clone(),
                format: None,
            },
            &mut tmp,
        )
        .expect("cross-store export should succeed");

        // Re-open and verify via zip reader on the real file
        let tmp_path = tmp.path().to_path_buf();
        let f = std::fs::File::open(&tmp_path).expect("open temp file");
        let mut zip = ZipArchive::new(f).expect("should be a valid zip");
        assert_eq!(zip.len(), 2, "ZIP should have decision.md + one attachment");

        let names: Vec<String> = (0..zip.len())
            .map(|i| zip.by_index(i).unwrap().name().to_string())
            .collect();
        assert!(
            names.contains(&"decision.md".to_string()),
            "ZIP must contain decision.md"
        );
        assert!(
            names.contains(&"attachments/evidence.pdf".to_string()),
            "ZIP must contain attachments/evidence.pdf"
        );

        let f2 = std::fs::File::open(&tmp_path).expect("re-open temp file");
        let mut zip2 = ZipArchive::new(f2).expect("reopen zip");
        let mut entry = zip2.by_name("attachments/evidence.pdf").unwrap();
        let mut content = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut content).unwrap();
        assert_eq!(
            content, pdf_bytes,
            "attachment bytes must be byte-equal to source"
        );
    }

    // ── Golden-fixture tests (ADR-035 determinism) ─────────────────────────────

    /// Stable identifiers for the golden fixture store.
    const GOLDEN_INSTANCE_ID: &str = "golden-exp-0000-4000-8000-000000000001";
    const GOLDEN_VIEW_ID: &str = "golden-exp-view-0000-4000-8000-000000000001";

    /// Build a canonical MemoryStore for golden-fixture comparison.
    ///
    /// Uses a Composition with a static preamble (no `{{...}}` template variables)
    /// and a DiscoveryQuery section pointing to a non-existent type with
    /// `emptyBehavior: hide`. The rendered `decision.md` contains exactly the
    /// preamble text — a single static heading — making the ZIP output byte-stable
    /// across any number of runs without any timestamp pinning.
    ///
    /// No attachments are linked: the instance has no `sourceRefs`, so the bundle
    /// contains only `decision.md`.
    fn canonical_golden_store() -> MemoryStore {
        let manifest = Manifest {
            ..Manifest::default()
        };

        let doc_view = Composition {
            schema: None,
            ai_guidance: None,
            lineage: None,
            provenance: None,
            updated_at: None,
            composite_renderers: None,
            id: GOLDEN_VIEW_ID.to_string(),
            namespace: "com.example.golden".to_string(),
            name: "golden-export-view".to_string(),
            version: 1,
            description: "Golden export test view".to_string(),
            container_type: None,
            root_type_refs: None,
            sections: vec![DocumentSection {
                composite_renderers: None,
                section_id: "content".to_string(),
                title: None,
                description: None,
                order: 0,
                source: SectionSource::DiscoveryQuery {
                    // Non-existent type — section always empty, hidden per EmptyBehavior::Hide.
                    query: srs_core::types::discovery::DiscoveryQuery {
                        type_namespace: Some("com.example.golden".to_string()),
                        type_name: Some("does-not-exist".to_string()),
                        ..Default::default()
                    },
                    container_ids: None,
                    container_scope: None,
                },
                render_view_id: None,
                type_dispatch: None,
                title_field_id: None,
                ordering: None,
                required: None,
                empty_behavior: Some(EmptyBehavior::Hide),
                relations_presentation: None,
            }],
            navigation_links: None,
            // Static preamble — no {{template}} variables — rendered output is byte-stable.
            export_config: Some(ExportConfig {
                format: Some("markdown".to_string()),
                preamble: Some("# Golden Export Bundle".to_string()),
                omit_empty_fields: None,
            }),
            depth_offset: None,
            theme_ref: None,
            theme_variants: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };

        let package = Package {
            id: "3b7e7870-ef24-501b-ba33-32cf1f4774c3".to_string(),
            namespace: "com.example.golden".to_string(),
            name: "golden-bundle".to_string(),
            version: "1.0.0".to_string(),
            fields: vec![],
            record_types: vec![],
            relation_type_definitions: vec![],
            views: vec![],
            compositions: vec![doc_view],
            themes: vec![],
            blueprints: vec![],
            protocols: vec![],
            root: std::path::PathBuf::from("/memory"),
            package_dependencies: vec![],
            vocabularies: vec![],
            lifecycles: vec![],
        };

        let store = MemoryStore::new(manifest, package);
        store
            .save_instance_json(
                "records/tier-2/golden-exp.json",
                &serde_json::json!({
                    "instanceId": GOLDEN_INSTANCE_ID,
                    "typeId": "type-placeholder-001",
                    "typeVersion": 1,
                    "typeNamespace": "com.example.golden",
                    "typeName": "placeholder",
                    "fieldValues": {}
                }),
            )
            .expect("save golden instance");
        store
    }

    /// Run export_record_bundle on the canonical golden store and return the ZIP bytes.
    fn export_bundle_bytes() -> Vec<u8> {
        let store = canonical_golden_store();
        let mut buf = Cursor::new(Vec::new());
        export_record_bundle(
            &store,
            ExportBundleInput {
                instance_id: GOLDEN_INSTANCE_ID.to_string(),
                view_id: GOLDEN_VIEW_ID.to_string(),
                format: None,
            },
            &mut buf,
        )
        .expect("export_record_bundle failed on canonical golden store");
        buf.into_inner()
    }

    fn golden_bundle_path() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/golden-export-bundle.zip")
    }

    /// Byte-stable golden-fixture test (ADR-035 determinism invariant).
    ///
    /// Regenerate after an intentional bundle format change:
    ///   REGENERATE_GOLDEN=1 cargo test -p srs-repository -- test_export_bundle_golden_fixture
    /// Then commit the updated golden-export-bundle.zip.
    #[test]
    fn test_export_bundle_golden_fixture() {
        let actual = export_bundle_bytes();

        if std::env::var("REGENERATE_GOLDEN").as_deref() == Ok("1") {
            std::fs::write(golden_bundle_path(), &actual).expect("write golden fixture");
            println!(
                "golden-export-bundle.zip regenerated ({} bytes)",
                actual.len()
            );
            return;
        }

        let expected = std::fs::read(golden_bundle_path()).expect(
            "golden fixture missing — run: \
            REGENERATE_GOLDEN=1 cargo test -p srs-repository -- test_export_bundle_golden_fixture",
        );

        assert_eq!(
            actual, expected,
            "export_record_bundle output differs from golden fixture.\n\
            If the bundle format changed intentionally, regenerate with:\n\
            REGENERATE_GOLDEN=1 cargo test -p srs-repository -- test_export_bundle_golden_fixture\n\
            Then commit the updated golden-export-bundle.zip."
        );
    }

    /// Within-process stability check: two calls in the same process must produce identical bytes.
    /// Cross-run determinism (ADR-035) is guarded by `test_export_bundle_golden_fixture`, which
    /// compares against a fixture written by a prior process invocation.
    #[test]
    fn test_export_bundle_determinism() {
        let run1 = export_bundle_bytes();
        let run2 = export_bundle_bytes();
        assert_eq!(
            run1, run2,
            "export_record_bundle must produce byte-identical output across independent runs \
            (ADR-035 determinism invariant)"
        );
    }

    /// Structural validation: verifies the bundle is a well-formed ZIP with the
    /// expected entries and that decision.md contains the rendered preamble.
    #[test]
    fn test_export_bundle_zip_contents() {
        let bytes = export_bundle_bytes();
        let mut zip = ZipArchive::new(Cursor::new(bytes)).expect("should be a valid ZIP");

        assert_eq!(
            zip.len(),
            1,
            "canonical bundle (no attachments) must contain exactly one entry"
        );

        let mut entry = zip.by_index(0).expect("entry 0");
        assert_eq!(
            entry.name(),
            "decision.md",
            "sole entry must be decision.md"
        );

        let mut content = String::new();
        std::io::Read::read_to_string(&mut entry, &mut content).expect("read decision.md");
        assert!(
            content.starts_with("# Golden Export Bundle"),
            "decision.md must start with the static preamble, got: {:?}",
            &content[..content.len().min(80)]
        );
    }

    /// Covers the collision-resolution branch (export_service.rs lines 63-67): two attachments
    /// sharing a basename get distinct ZIP entry names, and the output is byte-stable across runs.
    #[test]
    fn test_export_bundle_determinism_shared_basenames() {
        let instance_id = "5b0de100-0000-4000-8000-000000000099".to_string();
        let view_id = "view-sbn-0000-4000-8000-000000000099".to_string();
        let doc_id_1 = "162453ae-6ed9-5057-a8b8-9a833ed20822";
        let doc_id_2 = "93aa69f8-fb89-5830-b16c-356c798213f3";
        let pdf_bytes_1: &[u8] = b"q1 report bytes";
        let pdf_bytes_2: &[u8] = b"q2 report bytes";

        let make_store = || {
            let package = minimal_package_with_view(&view_id);
            let store = MemoryStore::new(Manifest::default(), package);
            store
                .save_instance_json(
                    "records/tier-2/sbn-dec.json",
                    &serde_json::json!({
                        "instanceId": instance_id,
                        "typeId": "type-sbn-001",
                        "typeVersion": 1,
                        "typeNamespace": "com.test",
                        "typeName": "sbn-decision",
                        "fieldValues": {}
                    }),
                )
                .unwrap();
            // RFC-038 [R25]: the sidecar itself is the document's identity — no
            // manifest.sourceDocumentIndex.
            store
                .save_instance_json(
                    "source-documents/q1-report.meta.json",
                    &serde_json::json!({
                        "documentId": doc_id_1,
                        "contentPath": "q1/report.pdf",
                        "contentType": "application/pdf",
                        "createdAt": "2026-01-01T00:00:00Z",
                        "title": "Q1 Report"
                    }),
                )
                .unwrap();
            store
                .save_instance_json(
                    "source-documents/q2-report.meta.json",
                    &serde_json::json!({
                        "documentId": doc_id_2,
                        "contentPath": "q2/report.pdf",
                        "contentType": "application/pdf",
                        "createdAt": "2026-01-01T00:00:00Z",
                        "title": "Q2 Report"
                    }),
                )
                .unwrap();
            link_attachment(
                &store,
                LinkAttachmentInput {
                    instance_id: instance_id.clone(),
                    document_id: doc_id_1.to_string(),
                },
            )
            .unwrap();
            link_attachment(
                &store,
                LinkAttachmentInput {
                    instance_id: instance_id.clone(),
                    document_id: doc_id_2.to_string(),
                },
            )
            .unwrap();
            store
                .save_binary_file("source-documents/q1/report.pdf", pdf_bytes_1)
                .unwrap();
            store
                .save_binary_file("source-documents/q2/report.pdf", pdf_bytes_2)
                .unwrap();
            store
        };

        let run = || {
            let store = make_store();
            let mut buf = Cursor::new(Vec::new());
            export_record_bundle(
                &store,
                ExportBundleInput {
                    instance_id: instance_id.clone(),
                    view_id: view_id.clone(),
                    format: None,
                },
                &mut buf,
            )
            .expect("export with shared-basename attachments should succeed");
            buf.into_inner()
        };

        let run1 = run();
        let run2 = run();
        assert_eq!(
            run1, run2,
            "export_record_bundle with shared-basename attachments must produce byte-identical \
            output (ADR-035 determinism invariant — collision-resolution path)"
        );

        // Verify collision resolution produced two distinct entry names.
        let mut zip = ZipArchive::new(Cursor::new(run1)).expect("valid ZIP");
        assert_eq!(zip.len(), 3, "ZIP must have decision.md + 2 attachments");
        let names: Vec<String> = (0..zip.len())
            .map(|i| zip.by_index(i).unwrap().name().to_string())
            .collect();
        assert!(names.contains(&"decision.md".to_string()));
        let attachment_names: Vec<&str> = names
            .iter()
            .filter(|n| n.starts_with("attachments/"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            attachment_names.len(),
            2,
            "must contain exactly 2 attachment entries; got: {:?}",
            names
        );
        assert_ne!(
            attachment_names[0], attachment_names[1],
            "collision-resolved attachment entries must have distinct names"
        );
        assert!(
            attachment_names
                .iter()
                .all(|n| n.starts_with("attachments/report.pdf")),
            "both entries must share the 'report.pdf' basename prefix; got: {:?}",
            attachment_names
        );
    }
}
