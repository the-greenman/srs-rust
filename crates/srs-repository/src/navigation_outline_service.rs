//! A readable, ordered, bounded outline of what a repository holds, and a coverage report of
//! what the outline does not reach (srs-rust#1490).
//!
//! The outline walks the root container and then each member's section container
//! (RFC-043 [R19]: the Container whose `anchorInstanceId` is the member), in the container's own
//! entry order (RFC-043 [R12]) and nesting (`depth`). It shows the *sections*: a member that
//! anchors no container is counted, never listed, so a section of 150 records costs one line.
//! `repository_navigation` keeps returning the `contains` part-of tree; this is the container
//! view of the same repository, one service for the CLI, WASM and MCP adapters.

use crate::container_service::{self, ContainerListFilter};
use crate::error::RepositoryError;
use crate::record_label;
use crate::record_store::{self, LoadedInstance};
use crate::repository_navigation_service::section_containers_by_root;
use crate::store::RepositoryStore;
use serde::{Deserialize, Serialize};
use srs_core::types::container::{Container, ContainerEntry};
use std::collections::{HashMap, HashSet};

/// The depth the first view of a repository stops at: the areas and their sections.
pub const DEFAULT_OUTLINE_DEPTH: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineNode {
    pub instance_id: String,
    pub display_label: String,
    /// The section container this member anchors, when it anchors one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section_container_id: Option<String>,
    /// Members of the section container (its entries), or the entries nested under this one
    /// when it anchors no container. `0` for a leaf.
    pub member_count: usize,
    /// Members of the section not listed here because they anchor no section (they are counted
    /// in `memberCount`). Omitted when zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unlisted_count: usize,
    /// True when the outline stopped at the requested depth though this section has sections.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<OutlineNode>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryOutline {
    pub root_container_id: String,
    pub title: String,
    pub depth: u32,
    pub sections: Vec<OutlineNode>,
    /// The outline as indented text, one line per section: label and member count.
    pub text: String,
}

/// What the outline does not reach. Informational, never an error.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigationCoverage {
    pub instance_count: usize,
    /// Instances that are a member of the root container or of a container reachable from it.
    pub reachable_instance_count: usize,
    pub container_count: usize,
    pub reachable_container_count: usize,
    /// Containers with no path from the root container.
    pub unreachable_containers: Vec<CoverageContainer>,
    /// Instances that are a member of no container at all.
    pub unplaced_instance_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageContainer {
    pub container_id: String,
    pub title: String,
    pub member_count: usize,
}

struct Walker<'a> {
    store: &'a dyn RepositoryStore,
    sections: HashMap<String, String>,
    field_names: HashMap<String, String>,
    identity_fields: HashMap<(String, u32), String>,
}

impl Walker<'_> {
    /// Whether any entry would be listed below the root: it anchors a section or has nested entries.
    fn has_sections(&self, entries: &[ContainerEntry], container_id: &str, skip: &str) -> bool {
        entries.iter().enumerate().any(|(i, e)| {
            e.instance_id != skip
                && (self
                    .sections
                    .get(&e.instance_id)
                    .is_some_and(|c| c != container_id)
                    || entries.get(i + 1).is_some_and(|n| n.depth() > e.depth()))
        })
    }

    fn label(&self, id: &str) -> Result<String, RepositoryError> {
        Ok(match record_store::get_instance_by_id(self.store, id)? {
            Some(LoadedInstance::Record(r)) => {
                record_label::record_display_label(&r, &self.identity_fields, &self.field_names)
            }
            Some(LoadedInstance::Note(n)) => n.title.unwrap_or_else(|| id.to_string()),
            None => id.to_string(),
        })
    }

    /// Nodes for `entries` at `base` depth and deeper, in entry order. `levels` is how many more
    /// levels of sections may be listed.
    fn nodes(
        &self,
        entries: &[ContainerEntry],
        container_id: &str,
        levels: u32,
        root: bool,
        skip: Option<&str>,
    ) -> Result<Vec<OutlineNode>, RepositoryError> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < entries.len() {
            let entry = &entries[i];
            // The run of entries nested under this one (deeper than it, until one that is not).
            let mut j = i + 1;
            while j < entries.len() && entries[j].depth() > entry.depth() {
                j += 1;
            }
            let nested = &entries[i + 1..j];
            i = j;
            if skip == Some(entry.instance_id.as_str()) {
                continue;
            }
            let anchored = self
                .sections
                .get(&entry.instance_id)
                .filter(|c| c.as_str() != container_id)
                .cloned();
            // Below the root only sections are listed; everything else is counted.
            if !root && anchored.is_none() && nested.is_empty() {
                continue;
            }
            out.push(self.node(entry, anchored, nested, levels)?);
        }
        Ok(out)
    }

    fn node(
        &self,
        entry: &ContainerEntry,
        anchored: Option<String>,
        nested: &[ContainerEntry],
        levels: u32,
    ) -> Result<OutlineNode, RepositoryError> {
        let mut node = OutlineNode {
            instance_id: entry.instance_id.clone(),
            display_label: self.label(&entry.instance_id)?,
            section_container_id: anchored.clone(),
            member_count: nested.len(),
            unlisted_count: 0,
            truncated: false,
            children: Vec::new(),
        };
        let (entries, owner): (Vec<ContainerEntry>, String) = match &anchored {
            Some(cid) => {
                let c = container_service::get_container(self.store, cid)?;
                (c.member_instance_ids.unwrap_or_default(), cid.clone())
            }
            None => (rebase(nested), String::new()),
        };
        if anchored.is_some() {
            node.member_count = entries.len();
        }
        let others = entries
            .iter()
            .filter(|e| e.instance_id != entry.instance_id)
            .count();
        if levels > 1 {
            let listed = self.nodes(
                &entries,
                &owner,
                levels - 1,
                false,
                Some(&entry.instance_id),
            )?;
            node.unlisted_count = others.saturating_sub(listed.len());
            node.children = listed;
        } else {
            node.truncated = self.has_sections(&entries, &owner, &entry.instance_id);
        }
        Ok(node)
    }
}

/// Entries re-based so the shallowest nested one is at depth 0.
fn rebase(entries: &[ContainerEntry]) -> Vec<ContainerEntry> {
    let min = entries.iter().map(|e| e.depth()).min().unwrap_or(0);
    entries
        .iter()
        .map(|e| ContainerEntry::at(e.instance_id.clone(), e.depth() - min))
        .collect()
}

/// The outline of the repository from its root container, `depth` levels of sections deep
/// (`None` = [`DEFAULT_OUTLINE_DEPTH`]; `Some(0)` lists no sections).
pub fn repository_outline(
    store: &dyn RepositoryStore,
    depth: Option<u32>,
) -> Result<RepositoryOutline, RepositoryError> {
    let depth = depth.unwrap_or(DEFAULT_OUTLINE_DEPTH);
    let manifest = store.load_manifest()?;
    let Some(root) = container_service::resolve_root_container(store, &manifest)? else {
        return Ok(RepositoryOutline {
            root_container_id: String::new(),
            title: String::new(),
            depth,
            sections: Vec::new(),
            text: String::new(),
        });
    };
    let (field_names, identity_fields) = record_label::build_label_indexes(store)?;
    let (sections, _ambiguous) = section_containers_by_root(store)?;
    let walker = Walker {
        store,
        sections,
        field_names,
        identity_fields,
    };
    let entries = root.member_instance_ids.clone().unwrap_or_default();
    let nodes = if depth == 0 {
        Vec::new()
    } else {
        walker.nodes(
            &entries,
            &root.container_id,
            depth,
            true,
            root.identity_instance_id.as_deref(),
        )?
    };
    let text = render_text(&root.title, &nodes);
    Ok(RepositoryOutline {
        root_container_id: root.container_id.clone(),
        title: root.title.clone(),
        depth,
        sections: nodes,
        text,
    })
}

fn render_text(title: &str, nodes: &[OutlineNode]) -> String {
    let mut out = format!("{title}\n");
    for n in nodes {
        render_node(n, 1, &mut out);
    }
    out
}

fn render_node(n: &OutlineNode, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    let count = if n.member_count > 0 {
        format!(" ({})", n.member_count)
    } else {
        String::new()
    };
    let more = if n.truncated { " …" } else { "" };
    out.push_str(&format!("{pad}{}{count}{more}\n", n.display_label));
    for c in &n.children {
        render_node(c, indent + 1, out);
    }
}

/// What the root container's outline does not reach: containers with no path from it, and
/// instances in no container. The measure of whether the repository's structure works.
pub fn navigation_coverage(
    store: &dyn RepositoryStore,
) -> Result<NavigationCoverage, RepositoryError> {
    let manifest = store.load_manifest()?;
    let all: Vec<_> = container_service::list_containers(store, &ContainerListFilter::default())?;
    let mut containers: HashMap<String, Container> = HashMap::new();
    for s in &all {
        if let Ok(c) = container_service::get_container(store, &s.container_id) {
            containers.insert(s.container_id.clone(), c);
        }
    }
    let (sections, _) = section_containers_by_root(store)?;
    let mut reachable: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = Vec::new();
    if let Some(root) = container_service::resolve_root_container(store, &manifest)? {
        queue.push(root.container_id.clone());
    }
    while let Some(id) = queue.pop() {
        if !reachable.insert(id.clone()) {
            continue;
        }
        let Some(c) = containers.get(&id) else {
            continue;
        };
        for m in c.member_ids() {
            if let Some(next) = sections.get(&m) {
                queue.push(next.clone());
            }
        }
        queue.extend(c.child_container_ids.clone().unwrap_or_default());
    }
    let mut reachable_instances: HashSet<String> = HashSet::new();
    let mut placed: HashSet<String> = HashSet::new();
    for (id, c) in &containers {
        let ids = c.member_ids();
        if reachable.contains(id) {
            reachable_instances.extend(ids.iter().cloned());
            reachable_instances.extend(c.identity_instance_id.clone());
        }
        placed.extend(ids);
    }
    let cat = store.catalog()?;
    let mut unplaced: Vec<String> = cat
        .instances
        .iter()
        .filter(|e| !placed.contains(&e.id))
        .map(|e| e.id.clone())
        .collect();
    unplaced.sort();
    let instance_ids: HashSet<&String> = cat.instances.iter().map(|e| &e.id).collect();
    let mut unreachable: Vec<CoverageContainer> = containers
        .iter()
        .filter(|(id, _)| !reachable.contains(*id))
        .map(|(id, c)| CoverageContainer {
            container_id: id.clone(),
            title: c.title.clone(),
            member_count: c.member_ids().len(),
        })
        .collect();
    unreachable.sort_by(|a, b| a.container_id.cmp(&b.container_id));
    Ok(NavigationCoverage {
        instance_count: cat.instances.len(),
        reachable_instance_count: reachable_instances
            .iter()
            .filter(|id| instance_ids.contains(id))
            .count(),
        container_count: containers.len(),
        reachable_container_count: reachable.len(),
        unreachable_containers: unreachable,
        unplaced_instance_ids: unplaced,
    })
}

impl NavigationCoverage {
    /// The report as plain text: counts, then the ids.
    pub fn to_text(&self) -> String {
        let mut out = format!(
            "Coverage\n  instances reachable from the root: {} of {}\n  containers reachable from the root: {} of {}\n",
            self.reachable_instance_count,
            self.instance_count,
            self.reachable_container_count,
            self.container_count
        );
        out.push_str(&format!(
            "  containers with no path from the root: {}\n",
            self.unreachable_containers.len()
        ));
        for c in &self.unreachable_containers {
            out.push_str(&format!(
                "    {} {} ({})\n",
                c.container_id, c.title, c.member_count
            ));
        }
        out.push_str(&format!(
            "  instances in no container: {}\n",
            self.unplaced_instance_ids.len()
        ));
        for id in &self.unplaced_instance_ids {
            out.push_str(&format!("    {id}\n"));
        }
        out
    }
}

/// `repo navigation` as the CLI and WASM present it: the `contains` tree, plus (when `outline`)
/// the container-order outline, plus (when `coverage`) the coverage report. With the outline the
/// tree is sections only unless a depth is given, so a text view never builds the full tree.
pub fn repository_navigation_view(
    store: &dyn RepositoryStore,
    depth: Option<u32>,
    outline: bool,
    coverage: bool,
) -> Result<
    (
        crate::repository_navigation_service::RepositoryNavigation,
        Option<RepositoryOutline>,
        Option<NavigationCoverage>,
    ),
    RepositoryError,
> {
    let nav_depth = if outline { Some(0) } else { depth };
    let navigation =
        crate::repository_navigation_service::repository_navigation_with_depth(store, nav_depth)?;
    let outline = if outline {
        Some(repository_outline(store, depth)?)
    } else {
        None
    };
    let coverage = if coverage {
        Some(navigation_coverage(store)?)
    } else {
        None
    };
    Ok((navigation, outline, coverage))
}
