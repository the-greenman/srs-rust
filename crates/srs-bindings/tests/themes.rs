//! Integration test for the WASM `get_theme` / `list_themes` bindings (#1558).
//!
//! Native Rust test: the bindings call the same `theme_service` reads as `srs theme get` and
//! `srs theme list`, so the service is exercised directly (`to_js()` panics off-wasm). The
//! wasm-pack build proves the `#[wasm_bindgen]` exports compile.

use srs_repository::theme_service::{self, GetThemeResult};

const THEME_ID: &str = "cbd967a2-c7b9-47f9-9204-c6e41f6fbbb9";

fn themed_srsj() -> String {
    serde_json::json!({
        "srsj": "2",
        "manifest": {
            "dataModelRevision": 2,
            "repositoryId": "test-repo-themes",
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "packageRef": {"mode": "local", "path": "package"}
        },
        "data": {
            "package/package.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                "id": "pkg-themes-001",
                "title": "Test Package",
                "description": "",
                "status": "active",
                "createdAt": "2026-01-01T00:00:00Z",
                "namespace": "com.test",
                "name": "test-package",
                "version": "1.0.0",
                "fields": [],
                "types": [],
                "relationTypes": [],
                "views": [],
                "compositions": [],
                "themes": ["themes/site.json"],
                "blueprints": []
            },
            "package/themes/site.json": {
                "id": THEME_ID,
                "namespace": "com.test",
                "name": "site-theme",
                "version": 1,
                "description": "A site theme",
                "targets": ["html"],
                "cssClassFields": ["tone"],
                "stylesheet": {"mode": "inline", "css": ":root{--x:1}"},
                "createdAt": "2026-01-01T00:00:00Z"
            }
        }
    })
    .to_string()
}

fn store() -> srs_repository::FileStore {
    srs_repository::srsj::open_srsj(
        &srs_repository::rfc052_root_container_migration_service::ladder_srsj_fixture(
            &themed_srsj(),
        )
        .expect("ladder"),
    )
    .expect("themed srsj must load")
}

#[test]
fn get_theme_returns_the_full_theme() {
    match theme_service::get_theme_by_id(&store(), THEME_ID).unwrap() {
        GetThemeResult::Found(theme) => {
            assert_eq!(theme.name, "site-theme");
            assert_eq!(theme.css_class_fields, Some(vec!["tone".to_string()]));
            assert_eq!(theme.stylesheet.unwrap()["mode"], "inline");
        }
        GetThemeResult::NotFound => panic!("theme must be found"),
    }
}

#[test]
fn get_theme_unknown_id_is_not_found() {
    assert!(matches!(
        theme_service::get_theme_by_id(&store(), "00000000-0000-0000-0000-000000000000").unwrap(),
        GetThemeResult::NotFound
    ));
}

#[test]
fn list_themes_lists_the_theme() {
    let themes = theme_service::list_themes_summary(&store()).unwrap();
    assert_eq!(themes.len(), 1);
    assert_eq!(themes[0].id, THEME_ID);
}
