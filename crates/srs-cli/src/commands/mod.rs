pub mod archive;
pub mod attachment;
pub mod blueprint;
pub mod composition;
pub mod container;
pub mod context;
pub mod field;
pub mod find;
pub mod instance;
pub mod lifecycle;
pub mod mcp;
pub mod migrate;
pub mod note;
pub mod package;
pub mod protocol;
pub mod record;
pub mod record_type;
pub mod registry;
pub mod relation;
pub mod relation_type;
pub mod render;
pub mod repo;
pub mod schema;
pub mod slice;
pub mod tag;
pub mod term;
pub mod theme;
pub mod tree;
pub mod view;
pub mod vocabulary;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use srs_repository::detect::find_repo_root;
use srs_repository::srsj::SrsjSession;
use srs_repository::{FileStore, RepositoryStore};
use std::path::{Path, PathBuf};

/// Output format for CLI commands
#[derive(Debug, Clone, Copy, Default, ValueEnum, PartialEq)]
pub enum OutputFormat {
    /// JSON output (default)
    #[default]
    Json,
    /// YAML output
    Yaml,
    /// Human-readable text output (planned, currently returns diagnostic)
    Text,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum StoreBackend {
    File,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryLocation {
    pub path: PathBuf,
    pub store: StoreBackend,
}

/// Resolve repository root from explicit path or auto-detect from cwd
pub fn resolve_repo(
    repo: Option<PathBuf>,
    backend: Option<StoreBackend>,
) -> Result<RepositoryLocation> {
    match (repo, backend) {
        (Some(path), Some(store)) => Ok(RepositoryLocation { path, store }),
        (Some(path), None) => Ok(RepositoryLocation {
            store: infer_store_from_location(&path),
            path,
        }),
        (None, Some(StoreBackend::File)) => {
            let cwd = std::env::current_dir()?;
            Ok(RepositoryLocation {
                path: find_repo_root(&cwd).context("Failed to find repository root")?,
                store: StoreBackend::File,
            })
        }
        (None, Some(StoreBackend::Json)) => {
            let cwd = std::env::current_dir()?;
            Ok(RepositoryLocation {
                path: find_json_repo_file(&cwd)
                    .map(|found| found.path)
                    .unwrap_or_else(|| cwd.join("repo.srsj")),
                store: StoreBackend::Json,
            })
        }
        (None, None) => resolve_repo_from_cwd(),
    }
}

/// Parse the canonical `namespace/name` type-filter form shared by `record list`,
/// `record create` and `find --type`.
pub(crate) fn parse_type_filter(type_filter: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = type_filter.split('/').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
        return None;
    }
    Some((parts[0].to_string(), parts[1].to_string()))
}

fn infer_store_from_location(path: &Path) -> StoreBackend {
    if path.extension().and_then(|ext| ext.to_str()) == Some("srsj") || path.is_file() {
        StoreBackend::Json
    } else {
        StoreBackend::File
    }
}

#[derive(Debug, Clone)]
struct DiscoveredRepo {
    path: PathBuf,
    distance: usize,
}

fn resolve_repo_from_cwd() -> Result<RepositoryLocation> {
    let cwd = std::env::current_dir()?;
    let file_repo = find_repo_root(&cwd).ok().map(|path| DiscoveredRepo {
        distance: ancestor_distance(&cwd, &path),
        path,
    });
    let json_repo = find_json_repo_file(&cwd);

    match (file_repo, json_repo) {
        (Some(file_repo), Some(json_repo)) if file_repo.distance == json_repo.distance => {
            Err(invalid_input(format!(
                "Found both file-backed and JSON-backed repositories at {}; pass --repo to choose one",
                file_repo.path.display()
            )))
        }
        (Some(file_repo), Some(json_repo)) if file_repo.distance < json_repo.distance => {
            Ok(RepositoryLocation {
                path: file_repo.path,
                store: StoreBackend::File,
            })
        }
        (Some(_), Some(json_repo)) => Ok(RepositoryLocation {
            path: json_repo.path,
            store: StoreBackend::Json,
        }),
        (Some(file_repo), None) => Ok(RepositoryLocation {
            path: file_repo.path,
            store: StoreBackend::File,
        }),
        (None, Some(json_repo)) => Ok(RepositoryLocation {
            path: json_repo.path,
            store: StoreBackend::Json,
        }),
        (None, None) => find_repo_root(&cwd)
            .context("Failed to find repository root")
            .map(|path| RepositoryLocation {
                path,
                store: StoreBackend::File,
            }),
    }
}

fn find_json_repo_file(start: &Path) -> Option<DiscoveredRepo> {
    let mut current = start.to_path_buf();
    let mut distance = 0;

    loop {
        let repo_file = current.join("repo.srsj");
        if repo_file.is_file() {
            return Some(DiscoveredRepo {
                path: repo_file,
                distance,
            });
        }

        if !current.pop() {
            return None;
        }
        distance += 1;
    }
}

fn ancestor_distance(start: &Path, ancestor: &Path) -> usize {
    start
        .strip_prefix(ancestor)
        .map(|relative| relative.components().count())
        .unwrap_or(usize::MAX)
}

fn resolve_repo_for_create(
    repo: Option<PathBuf>,
    backend: Option<StoreBackend>,
) -> Result<RepositoryLocation> {
    match (repo, backend) {
        (Some(path), Some(store)) => Ok(RepositoryLocation { path, store }),
        (Some(path), None) => Ok(RepositoryLocation {
            store: infer_store_from_location(&path),
            path,
        }),
        (None, Some(StoreBackend::Json)) => Ok(RepositoryLocation {
            path: std::env::current_dir()?.join("repo.srsj"),
            store: StoreBackend::Json,
        }),
        (None, _) => Ok(RepositoryLocation {
            path: std::env::current_dir()?,
            store: StoreBackend::File,
        }),
    }
}

#[derive(Parser)]
#[command(name = "srs")]
#[command(about = "Semantic Record System CLI")]
#[command(version)]
pub struct Cli {
    /// Repository path (defaults to auto-detect from current directory)
    #[arg(long, global = true)]
    pub repo: Option<PathBuf>,

    /// Output format
    #[arg(long, global = true, value_enum, default_value = "json")]
    pub format: OutputFormat,

    /// Storage backend override. By default the backend is inferred from the repository location.
    #[arg(long = "store", global = true, value_enum)]
    pub store: Option<StoreBackend>,

    /// Pretty-print JSON output (no effect on text format)
    #[arg(long, global = true)]
    pub pretty: bool,

    /// Container scope: constrains list/create/delete to this container's membership; on `context record` it adds the record's arrangement subtree in this container
    #[arg(long = "container", global = true)]
    pub container_id: Option<String>,

    /// Session actor for everything this invocation creates (RFC-046 `createdBy`):
    /// JSON `{"kind":"human|ai","id":"<non-empty>","name":"<optional>"}`. Defaults to the
    /// `SRS_ACTOR` environment variable; with neither, creations are unattributed. Host
    /// configuration only — a request payload never carries it. An invalid value refuses
    /// every creating command (`actor-invalid`); a corpus below dataModelRevision 9 refuses
    /// an actor session (`revision-too-old`) until `repo apply-migration --id
    /// rfc046-actor-provenance`. A `.srsj` migrated in memory on open refuses every
    /// write first (`migration-required-before-write`) until its migrations are applied.
    #[arg(long, global = true)]
    pub actor: Option<String>,

    #[command(subcommand)]
    pub command: Commands,
}

/// Parse the host-supplied actor text. Text that is not JSON is kept as a JSON
/// string so it fails R1 at the first creating operation (`actor-invalid`) rather
/// than silently meaning "no actor".
pub(crate) fn parse_actor_arg(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.to_string()))
}

/// Global CLI context passed to command handlers
#[allow(dead_code)]
pub struct CliContext {
    pub repo: PathBuf,
    pub store: StoreBackend,
    pub format: OutputFormat,
    pub pretty: bool,
    pub container_id: Option<String>,
    /// RFC-046 session actor (raw JSON), from `--actor` / `SRS_ACTOR`.
    pub actor: Option<serde_json::Value>,
}

pub fn with_store<T>(
    ctx: &CliContext,
    f: impl FnOnce(&dyn RepositoryStore) -> Result<T>,
) -> Result<T> {
    match ctx.store {
        StoreBackend::File => {
            let store = FileStore::new(&ctx.repo);
            store.set_session_actor(ctx.actor.clone());
            f(&store)
        }
        StoreBackend::Json => {
            // `.srsj` is a carrier, not a store (RFC-038 [R19], ADR-038):
            // decode → operate on the tree session → project back, and only
            // when the tree actually changed.
            let mut session = SrsjSession::open(&ctx.repo).with_context(|| {
                format!("Failed to open .srsj session at {}", ctx.repo.display())
            })?;
            session.store().set_session_actor(ctx.actor.clone());
            let result = f(session.store())?;
            session.flush()?;
            Ok(result)
        }
    }
}

/// `with_store` for the migration tooling surface only (`repo migrations`,
/// `repo apply-migration`): the store is opened under the RFC-038 [R21]
/// migrator exemption so pre-generation-2 repositories can be inspected and
/// transformed. Every other command uses [`with_store`] and rejects them.
pub fn with_migration_store<T>(
    ctx: &CliContext,
    f: impl FnOnce(&dyn RepositoryStore) -> Result<T>,
) -> Result<T> {
    match ctx.store {
        StoreBackend::File => {
            let store = FileStore::new(&ctx.repo).with_rfc038_exemption();
            f(&store)
        }
        StoreBackend::Json => {
            let mut session = SrsjSession::open_for_migration(&ctx.repo).with_context(|| {
                format!("Failed to open .srsj session at {}", ctx.repo.display())
            })?;
            let result = f(session.store())?;
            session.flush()?;
            Ok(result)
        }
    }
}

/// Create a new file-backed store at `path` and call `f` with it.
///
/// Used by commands that initialize a brand-new repository at a target
/// directory (e.g. `archive unpack`). Unlike `with_store`, the store is
/// always `FileStore` — the `--store` flag is intentionally ignored here
/// because in-memory stores make no sense for commands that persist a new
/// repository to disk.
pub fn with_new_file_store<T>(
    path: &Path,
    f: impl FnOnce(&dyn RepositoryStore) -> Result<T>,
) -> Result<T> {
    let store = FileStore::new(path);
    f(&store)
}

#[derive(Subcommand)]
pub enum Commands {
    /// Note management commands
    #[command(subcommand)]
    Note(NoteCommand),
    /// Read any instance (Note or Record) without knowing its tier
    #[command(subcommand)]
    Instance(InstanceCommand),
    /// JSON Schema generation (RFC-035)
    #[command(subcommand)]
    Schema(SchemaCommand),
    /// Repository inspection commands
    #[command(subcommand)]
    Repo(RepoCommand),
    /// Migration handoff commands
    #[command(subcommand)]
    Migrate(MigrateCommand),
    /// Tag definition management commands
    #[command(subcommand)]
    Tag(TagCommand),
    /// Relation type definition commands
    #[command(subcommand)]
    RelationType(RelationTypeCommand),
    /// Field definition commands
    #[command(subcommand)]
    Field(FieldCommand),
    /// Type definition commands
    #[command(subcommand)]
    Type(TypeCommand),
    /// Generic record commands
    #[command(subcommand)]
    Record(RecordCommand),
    /// Relation commands
    #[command(subcommand)]
    Relation(RelationCommand),
    /// Protocol definition commands
    #[command(subcommand)]
    Protocol(ProtocolCommand),
    /// Blueprint definition commands
    #[command(subcommand)]
    Blueprint(BlueprintCommand),
    /// Container grouping and membership commands
    #[command(subcommand)]
    Container(ContainerCommand),
    /// Render document outputs from Compositions
    #[command(subcommand)]
    Render(RenderCommand),
    /// Package management commands
    #[command(subcommand)]
    Package(PackageCommand),
    /// Theme definition management
    #[command(subcommand)]
    Theme(ThemeCommand),
    /// View (L1 field view) definition management
    #[command(subcommand)]
    View(ViewCommand),
    /// Composition (L2 render view) definition management
    #[command(subcommand, name = "composition")]
    Composition(CompositionCommand),
    /// Vocabulary definition commands (RFC-006)
    #[command(subcommand)]
    Vocabulary(VocabularyCommand),
    /// Lifecycle definition commands (RFC-006)
    #[command(subcommand)]
    Lifecycle(LifecycleCommand),
    /// Term definition commands (RFC-006)
    #[command(subcommand)]
    Term(TermCommand),
    /// Model Context Protocol server (stdio)
    #[command(subcommand)]
    Mcp(mcp::McpCommand),
    /// Show the hierarchical record tree rooted at top-level or specified instances
    Tree(TreeArgs),
    /// Discover instances by structured filters + content search (ext:discovery)
    Find(FindArgs),
    /// Registry catalog commands (ext:registry)
    #[command(subcommand)]
    Registry(RegistryCommand),
    /// Addressability context-query commands (ext:addressability)
    #[command(subcommand)]
    Context(context::ContextCommand),
    /// Source document attachment commands
    #[command(subcommand)]
    Attachment(AttachmentCommand),
    /// Archive pack/unpack commands (.srs SRSzip format, ADR-036)
    #[command(subcommand)]
    Archive(ArchiveCommand),
    /// RFC-026 container slices: one container as a standalone .srs (ADR-051)
    #[command(subcommand)]
    Slice(SliceCommand),
}

#[derive(Subcommand)]
pub enum SliceCommand {
    /// Export the container named by the global `--container` as a standalone
    /// `.srs` slice archive (RFC-026): its records, the relations among them,
    /// its sub-containers, their source documents and every package they use;
    /// cut relations are recorded in the manifest's `slice.externalRelationRefs`.
    Export {
        /// Output file path for the .srs slice archive
        output: PathBuf,
    },
}

#[derive(Subcommand)]
pub enum AttachmentCommand {
    /// List source documents in the repository (walks subdirectories)
    List,
    /// Add a file as a source-document attachment
    Add {
        /// Path to the local source file to store
        source: std::path::PathBuf,
        /// Optional subdirectory within source-documents/ (e.g. "phase-1")
        #[arg(long)]
        subdir: Option<String>,
        /// Optional human-readable title for the attachment
        #[arg(long)]
        title: Option<String>,
        /// MIME type override (auto-detected from file extension if omitted)
        #[arg(long = "content-type")]
        content_type: Option<String>,
    },
    /// Link an existing source document to a record via sourceRole:attaches
    Link {
        /// Instance ID of the record to attach the document to
        instance_id: String,
        /// Document ID of the source document to link (must exist in source-documents/)
        document_id: String,
    },
    /// Remove the sourceRole:attaches link from one record; the file stays
    Unlink {
        /// Instance ID of the record (or note) to unlink the document from
        instance_id: String,
        /// Document ID of the linked source document
        document_id: String,
    },
    /// Delete a source document (content file and sidecar). Refuses while any
    /// record still references it, unless --force removes those references too.
    Remove {
        /// Document ID of the source document to delete
        document_id: String,
        /// Also remove every reference to the document from records and notes
        #[arg(long)]
        force: bool,
    },
    /// Rewrite a source document's sidecar `contentPath`, `title` or `contentType` in place,
    /// keeping its documentId and every other key. A contentPath must resolve under
    /// sourceDocumentsPath (I-109), in the sidecar's own directory (I-110), and name a file.
    Update {
        /// Document ID of the source document to update
        document_id: String,
        /// New contentPath, relative to sourceDocumentsPath
        #[arg(long = "content-path")]
        content_path: Option<String>,
        /// New human-readable title
        #[arg(long)]
        title: Option<String>,
        /// New MIME type
        #[arg(long = "content-type")]
        content_type: Option<String>,
    },
    /// Resolve linked attachments for a list of record instance IDs (reads JSON from stdin).
    ///
    /// Input: `{"instanceIds": ["<uuid>", ...]}` (from a rendered composition projection).
    ResolveViewAttachments,
    /// Read the current attachment policy from the optional com.semanticops.base/repo_settings
    /// record. Returns built-in defaults when no policy record exists.
    PolicyGet,
}

#[derive(Subcommand)]
pub enum ArchiveCommand {
    /// Pack the current repository into a deterministic .srs archive (SRSzip).
    /// Output is byte-identical across runs on the same repository state (ADR-033, ADR-036).
    Pack {
        /// Output file path for the .srs archive
        #[arg(long)]
        output: PathBuf,
    },
    /// Unpack a .srs archive into a new repository directory.
    Unpack {
        /// Path to the .srs archive file to unpack
        source: PathBuf,
        /// Target directory to create the repository in
        #[arg(long)]
        target: PathBuf,
    },
}

#[derive(Subcommand)]
pub enum ContainerCommand {
    /// List all containers, optionally filtered by containerType or membership role
    List {
        /// Filter by containerType
        #[arg(long = "type")]
        container_type: Option<String>,
        /// Return only containers where this instance appears in memberInstanceIds (or a child container's)
        #[arg(long = "member")]
        member_instance_id: Option<String>,
        /// Return only containers whose anchorInstanceId is this instance (RFC-043: roots are gone)
        #[arg(long = "root")]
        anchor_instance_id: Option<String>,
    },
    /// Create a new container (reads JSON from stdin)
    Create,
    /// Get a container by ID
    Get { container_id: String },
    /// Update a container (reads partial JSON patch from stdin)
    Update { container_id: String },
    /// Copy a container: shares the member records, forks only the anchor (derived-from)
    Copy {
        container_id: String,
        /// Title of the copy (default: "<title> (copy)")
        #[arg(long)]
        title: Option<String>,
        /// Id of the copy (default: minted; an existing id is refused)
        #[arg(long = "new-id")]
        new_container_id: Option<String>,
    },
    /// Delete a container by ID
    Delete { container_id: String },
    /// What deleting these containers takes with them: the instances only they hold (no other
    /// container lists them, and no record that stays derives from them). `--apply` deletes them
    /// and the containers (srs-rust#1436).
    DeletePlan {
        #[arg(required = true)]
        container_ids: Vec<String>,
        /// Carry out the plan: delete those instances (relations cascaded), then the containers
        #[arg(long)]
        apply: bool,
    },
    /// Member instance management
    #[command(subcommand)]
    Members(ContainerMembersCommand),
    /// Validate container invariants
    Validate { container_id: String },
    /// Resolve a structured container view: root + ordered members + Composition-driven
    /// column spec + per-member display label (issue #254).
    ResolveView {
        container_id: String,
        /// Optional Composition UUID override; defaults to the view matched from the
        /// container's root type binding.
        #[arg(long = "view-id")]
        view_id: Option<String>,
    },
}

const RELATIVE_FLAGS: [&str; 7] = ["before", "after", "into", "indent", "outdent", "up", "down"];

#[derive(Subcommand)]
pub enum ContainerMembersCommand {
    /// List the container's arrangement: entries `{instanceId, depth?}` in order (RFC-043)
    List { container_id: String },
    /// The derived outline: entries and document body with parent, depth and run (RFC-043)
    Outline { container_id: String },
    /// Add a member; appends at depth 0 unless --position / --depth / --before|--after|--into
    Add {
        container_id: String,
        instance_id: String,
        /// 0-based position to insert at (default: append)
        #[arg(long, conflicts_with_all = ["before", "after", "into"])]
        position: Option<usize>,
        /// Nesting depth (default 0)
        #[arg(long, conflicts_with_all = ["before", "after", "into"])]
        depth: Option<u32>,
        /// Place just before this entry (its sibling)
        #[arg(long, value_name = "ID", conflicts_with_all = ["after", "into"])]
        before: Option<String>,
        /// Place just after this entry's run (its sibling)
        #[arg(long, value_name = "ID", conflicts_with = "into")]
        after: Option<String>,
        /// Place as the last child of this entry
        #[arg(long, value_name = "ID")]
        into: Option<String>,
    },
    /// Remove a member; its descendants are promoted one level
    Remove {
        container_id: String,
        instance_id: String,
    },
    /// Move an entry's run: --position/--depth (absolute), or one relative flag
    Move {
        container_id: String,
        instance_id: String,
        /// 0-based position, against the list without the moved run (default: stay)
        #[arg(long, conflicts_with_all = RELATIVE_FLAGS)]
        position: Option<usize>,
        /// New depth for the entry (its descendants shift with it)
        #[arg(long, conflicts_with_all = RELATIVE_FLAGS)]
        depth: Option<u32>,
        /// Move just before this entry (its sibling)
        #[arg(long, value_name = "ID", conflicts_with_all = ["after", "into", "indent", "outdent", "up", "down"])]
        before: Option<String>,
        /// Move just after this entry's run (its sibling)
        #[arg(long, value_name = "ID", conflicts_with_all = ["into", "indent", "outdent", "up", "down"])]
        after: Option<String>,
        /// Move to be the last child of this entry
        #[arg(long, value_name = "ID", conflicts_with_all = ["indent", "outdent", "up", "down"])]
        into: Option<String>,
        /// Depth + 1, clamped to the previous entry's depth + 1
        #[arg(long, conflicts_with_all = ["outdent", "up", "down"])]
        indent: bool,
        /// Depth - 1
        #[arg(long, conflicts_with_all = ["up", "down"])]
        outdent: bool,
        /// Swap with the previous sibling
        #[arg(long, conflicts_with = "down")]
        up: bool,
        /// Swap with the next sibling
        #[arg(long)]
        down: bool,
    },
    /// Remove every entry whose instance no longer resolves (RFC-043 repair); re-attach
    /// orphans and loop breaks, and remove a container directory with no head (RFC-051 [R11])
    Repair { container_id: String },
}

#[derive(Subcommand)]
pub enum InstanceCommand {
    /// Get an instance by ID: a Note or a Record, tagged by `kind`
    Get {
        /// Instance ID (Note or Record)
        id: String,
    },
}

#[derive(Subcommand)]
pub enum NoteCommand {
    /// List notes in the repository
    List {
        /// Filter by tag
        #[arg(long)]
        tag: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Get a note by ID
    Get {
        /// Note instance ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Create a new note (reads JSON from stdin)
    Create {
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Update an existing note (reads JSON from stdin)
    Update {
        /// Note instance ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Delete a note by ID
    Delete {
        /// Note instance ID
        id: String,
        /// Delete the note even though Relations target it (e.g. records
        /// `derived-from` it), removing them with it. Without this flag such a
        /// note is refused rather than silently severing them (srs-rust#1486).
        #[arg(long)]
        cascade: bool,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Tag management commands
    #[command(subcommand)]
    Tag(NoteTagCommand),
    /// List foundation notes selected by deterministic tag signals
    Foundations {
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Graduate a note to a typed record (reads CreateRecordInput JSON from stdin)
    Graduate {
        /// Note instance ID to graduate
        id: String,
        /// Target type in namespace/name format (e.g. com.example/article)
        #[arg(long = "type")]
        type_ref: String,
        /// Optional type version override (defaults to latest)
        #[arg(long)]
        type_version: Option<u32>,
    },
}

#[derive(Subcommand)]
pub enum NoteTagCommand {
    /// Add a tag to a note
    Add {
        /// Note instance ID
        id: String,
        /// Tag to add
        tag: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Remove a tag from a note
    Remove {
        /// Note instance ID
        id: String,
        /// Tag to remove
        tag: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// List all distinct tags used across tier-0 notes, with note counts
    List,
    /// Audit note tag usage (replaces audit-tags); optionally scoped to a note's tags
    Map {
        /// Scope audit to notes sharing tags with this note ID
        #[arg(long)]
        id: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum RepoCommand {
    /// Create a new repository at the target path
    Create {
        /// Repository ID (UUID); auto-generated if omitted
        #[arg(long = "repository-id")]
        repository_id: Option<String>,
        /// Repository namespace
        #[arg(long)]
        namespace: String,
        /// Repository title (display name)
        #[arg(long)]
        title: Option<String>,
        /// Repository description
        #[arg(long)]
        description: Option<String>,
        /// SRS version stored in manifest (default: 2.0-draft)
        #[arg(long = "srs-version")]
        srs_version: Option<String>,
        /// Primary package ID (UUID); auto-generated if omitted
        #[arg(long = "package-id")]
        package_id: Option<String>,
        /// Primary package name (default: primary)
        #[arg(long = "package-name")]
        package_name: Option<String>,
        /// Primary package version (default: 1.0.0)
        #[arg(long = "package-version")]
        package_version: Option<String>,
        /// Primary package namespace (defaults to repository namespace)
        #[arg(long = "package-namespace")]
        package_namespace: Option<String>,
    },
    /// Copy a repository from source to target path using logical portability
    Copy {
        /// Source repository root
        #[arg(long = "from")]
        from: PathBuf,
        /// Target repository root
        #[arg(long = "to")]
        to: PathBuf,
        /// Source store backend override. By default inferred from --from.
        #[arg(long = "from-store", value_enum)]
        from_store: Option<StoreBackend>,
        /// Target store backend override. By default inferred from --to.
        #[arg(long = "to-store", value_enum)]
        to_store: Option<StoreBackend>,
    },
    /// Report what bringing new items in from another copy (a `.srs` archive) of this
    /// repository would do. Writes nothing.
    MergePreview {
        /// The `.srs` archive of the other copy
        #[arg(long = "from")]
        from: PathBuf,
        /// Read a selection from stdin and answer for exactly that choice
        #[arg(long = "selection")]
        selection: bool,
    },
    /// Bring the items chosen on stdin in from another copy (a `.srs` archive), unchanged,
    /// or refuse and write nothing. Stdin: `{instanceIds?, relationIds?, containerIds?,
    /// containerEntries?: [{containerId, instanceId}]}`, ids from `repo merge-preview`.
    MergeApply {
        /// The `.srs` archive of the other copy
        #[arg(long = "from")]
        from: PathBuf,
    },
    /// Diff two repository copies, keyed on stable instance_id / relation_id
    Diff {
        /// Source (from) repository root
        #[arg(long = "from")]
        from: PathBuf,
        /// Target (to) repository root
        #[arg(long = "to")]
        to: PathBuf,
        /// Source store backend override. By default inferred from --from.
        #[arg(long = "from-store", value_enum)]
        from_store: Option<StoreBackend>,
        /// Target store backend override. By default inferred from --to.
        #[arg(long = "to-store", value_enum)]
        to_store: Option<StoreBackend>,
    },
    /// Emit a deterministic repository map
    Map {
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Validate all repository instances against their canonical JSON schemas
    Validate {
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Resolve structural repository navigation from the root container
    Navigation {
        /// Bound the descent below each section (0 = sections only). JSON: omitted = the
        /// full part-of tree. With the global `--format text` (an indented outline of display
        /// label and member count per section, in container order): omitted = 2 (the areas and their sections)
        #[arg(long)]
        depth: Option<u32>,
        /// Add a coverage report: containers with no path from the root container and
        /// instances in no container, as counts with ids (informational)
        #[arg(long)]
        coverage: bool,
    },
    /// Render an llms.txt-style agent-readable index of the repository
    #[command(name = "agent-index")]
    AgentIndex {
        /// Leave out the core package's own types (they describe the standard, not this repository)
        #[arg(long)]
        exclude_core_types: bool,
        /// Leave out the instance counts, which go stale as records are added
        #[arg(long)]
        no_counts: bool,
    },
    /// Point manifest.rootContainerId at an existing container (RFC-052 [R8]). Pointer-only:
    /// no container changes, and the previous root stays an ordinary container. An id that
    /// names no container is refused (`container-not-found`). Change a root's title,
    /// identity or members with `container update`.
    #[command(name = "set-root-container")]
    SetRootContainer {
        #[arg(long = "container-id")]
        container_id: String,
    },
    /// Refused from dataModelRevision 10 (`manifest-root-container-missing`): a manifest
    /// must name its root container (RFC-052 [R1]). Point it at another container with
    /// `repo set-root-container` instead. Nothing is written.
    #[command(name = "unset-root-container")]
    UnsetRootContainer,
    /// Extension management commands
    #[command(subcommand)]
    Extensions(RepoExtensionsCommand),
    /// Declared-presentation management (manifest.renderedPresentations, RFC-015 [N+31])
    #[command(subcommand)]
    Presentation(RepoPresentationCommand),
    /// The repository's own guidance for AI agents (manifest.aiGuidance), which MCP servers
    /// append to their `initialize` instructions
    #[command(subcommand)]
    Guidance(RepoGuidanceCommand),
    /// Re-stamp a seed .srsj with a new repository identity.
    /// Modifies the file at --repo in place. Requires the seed to carry meta.upstreamPackage.
    #[command(name = "init-new")]
    InitNew {
        /// Repository ID (UUID); auto-generated if omitted
        #[arg(long = "repository-id")]
        repository_id: Option<String>,
        /// Repository namespace (reverse-DNS, e.g. com.myorg.governance)
        #[arg(long)]
        namespace: String,
        /// Repository title (display name)
        #[arg(long)]
        title: String,
        /// Repository description
        #[arg(long)]
        description: Option<String>,
    },
    /// Normalise instance file paths in-place to the canonical slug-id8 convention.
    /// Only valid for file-backed repositories. Idempotent — safe to run multiple times.
    Upgrade,
    /// Graduate the Tier-0 identity note to a com.semanticops.core/purpose Tier-2 Record
    /// and repoint the root container's identityInstanceId to the new record.
    #[command(name = "migrate-identity")]
    MigrateIdentity,
    /// List all registered migrations and their applicability status for this repository.
    Migrations,
    /// Apply a registered migration by id.
    #[command(name = "apply-migration")]
    ApplyMigration {
        /// Migration id to apply (e.g. "migrate-identity", "repo-upgrade")
        #[arg(long)]
        id: String,
    },
    /// Detect and repair damage from raw file adds and manual edits (srs-rust#857):
    /// duplicate instance ids, dangling container/relation references, relation
    /// filename/id mismatches, and retired manifest keys. Dry-run by default;
    /// pass --fix to apply repairs. Never runs implicitly on any load path.
    Doctor {
        /// Apply the deterministic repairs. Without this flag, doctor only reports.
        #[arg(long)]
        fix: bool,
    },
}

#[derive(Subcommand)]
pub enum RepoExtensionsCommand {
    /// List declared extensions
    List {
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Enable (add) a declared extension
    Enable {
        /// Extension ID to enable (e.g., ext:repository)
        extension_id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Disable (remove) a declared extension
    Disable {
        /// Extension ID to disable (e.g., ext:repository)
        extension_id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Report declared vs supported vs content-detected extension conformance
    Conformance,
}

#[derive(Subcommand)]
pub enum RepoPresentationCommand {
    /// List declared presentations
    List,
    /// Declare a Composition as a rendered presentation. Validates that the composition
    /// resolves and that --output-path is not already claimed by another composition's
    /// declared presentation. Idempotent when this exact composition is already declared.
    Add {
        #[arg(long = "composition-id")]
        composition_id: String,
        /// Path hint for rendered export scripts (e.g. "../docs/spec/doc.md")
        #[arg(long = "output-path")]
        output_path: String,
        /// Output format hint (e.g. "markdown", "html"). Informational only.
        /// Named --render-format (not --format) to avoid colliding with the
        /// global --format output-mode flag.
        #[arg(long = "render-format")]
        render_format: Option<String>,
        /// Mark this presentation as the viewer's default selection
        #[arg(long)]
        default: bool,
    },
    /// Remove a declared presentation by composition id. No-op if not declared.
    Remove {
        #[arg(long = "composition-id")]
        composition_id: String,
    },
}

#[derive(Subcommand)]
pub enum RepoGuidanceCommand {
    /// Show manifest.aiGuidance (`null` when the manifest has none)
    Get,
    /// Replace manifest.aiGuidance, touching nothing else in the manifest (`{}` removes it). Stdin:
    /// `{summary?, navigationHints?, suggestedEntryPoints?}`; an entry point is an instance
    /// path or id and is stored as the instance's path. One that names no instance is
    /// refused (`instance-not-found`) and nothing is written
    Set,
}

#[derive(Subcommand)]
pub enum MigrateCommand {
    /// Emit a migration handoff packet
    Packet {
        /// Emit the foundation migration profile
        #[arg(long)]
        foundation: bool,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum RelationTypeCommand {
    /// List relation type definitions loaded from the package
    List {
        /// Filter by status (active, deprecated, tombstone, retired)
        #[arg(long)]
        status: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Get a relation type definition by its UUID id
    Get {
        /// The UUID id of the relation type definition
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Create a new relation type definition (reads JSON from stdin)
    Create {
        /// Package boundary path (omit for primary package, pass path for sub-package)
        #[arg(long)]
        package: Option<String>,
    },
    /// Update an existing relation type definition (reads JSON from stdin)
    Update {
        /// The UUID id of the relation type definition to update
        id: String,
    },
    /// Delete a relation type definition by its UUID id
    Delete {
        /// The UUID id of the relation type definition to delete
        id: String,
    },
}

#[derive(Subcommand)]
pub enum TagCommand {
    /// List tag terms from package vocabularies (RFC-006)
    List {
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Get a vocabulary term by ID
    Get {
        /// Term ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum VocabularyCommand {
    /// List all vocabularies in the package
    List {
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Get a vocabulary by id
    Get {
        /// Vocabulary UUID id
        id: String,
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Create a new vocabulary (reads JSON from stdin)
    Create {
        /// Package boundary path (omit for primary package, pass path for sub-package)
        #[arg(long)]
        package: Option<String>,
    },
    /// Add a term to an existing vocabulary (reads term JSON from stdin)
    TermCreate {
        /// Vocabulary UUID id to add the term to
        #[arg(long = "vocabulary-id")]
        vocabulary_id: String,
    },
    /// Promote a vocabulary from open to closed mode (V10 pre-flight)
    Promote {
        /// Vocabulary UUID id to promote
        id: String,
    },
    /// Inspect the in-use tag set for an open vocabulary (V10 pre-flight, read-only)
    DeriveTagSet {
        /// Vocabulary UUID id to derive the tag set for
        id: String,
    },
}

#[derive(Subcommand)]
pub enum LifecycleCommand {
    /// List all lifecycles in the package
    List {
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Get a lifecycle by id
    Get {
        /// Lifecycle UUID id
        id: String,
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Create a lifecycle (reads full Lifecycle JSON from stdin)
    Create {
        /// Package boundary path (omit for primary package, pass path for sub-package)
        #[arg(long)]
        package: Option<String>,
    },
    /// Update an existing lifecycle (reads full Lifecycle JSON from stdin, RFC-028)
    Update {
        /// Lifecycle UUID id — must match the `id` field in the stdin body
        id: String,
    },
}

#[derive(Subcommand)]
pub enum TermCommand {
    /// List all terms from all package vocabularies
    List,
    /// Get a term by id
    Get {
        /// Term UUID id
        id: String,
    },
}

#[derive(Subcommand)]
pub enum ThemeCommand {
    /// List theme definitions
    List {
        /// Filter by namespace
        #[arg(long)]
        namespace: Option<String>,
    },
    /// Get a theme definition by ID
    Get {
        /// Theme ID
        id: String,
    },
    /// Create a new theme definition (reads JSON from stdin)
    Create {
        /// Package boundary path (omit for primary package, pass path for sub-package)
        #[arg(long)]
        package: Option<String>,
    },
    /// Update a theme definition (reads full JSON from stdin)
    Update {
        /// Theme ID
        id: String,
    },
    /// Delete a theme definition by ID
    Delete {
        /// Theme ID
        id: String,
    },
}

#[derive(Subcommand)]
pub enum ViewCommand {
    /// List view (L1) definitions
    List {
        /// Filter by namespace
        #[arg(long)]
        namespace: Option<String>,
        /// Filter by compatible semantic object type hint
        #[arg(long = "type-id")]
        type_id: Option<String>,
    },
    /// Get a view definition by ID
    Get {
        /// View ID
        id: String,
    },
    /// Create a new view definition (reads JSON from stdin)
    Create {
        /// Package boundary path (omit for primary package, pass path for sub-package)
        #[arg(long)]
        package: Option<String>,
    },
    /// Update a view definition (reads full JSON from stdin)
    Update {
        /// View ID
        id: String,
    },
    /// Delete a view definition by ID
    Delete {
        /// View ID
        id: String,
    },
}

#[derive(Subcommand)]
pub enum CompositionCommand {
    /// List Composition (L2) definitions
    List {
        /// Filter by namespace
        #[arg(long)]
        namespace: Option<String>,
        /// Filter by exact view name
        #[arg(long)]
        name: Option<String>,
        /// Filter by containerType
        #[arg(long = "container-type")]
        container_type: Option<String>,
        /// Filter to views whose rootTypeRefs include this Type UUID (RFC-009)
        #[arg(long = "root-type")]
        root_type: Option<String>,
    },
    /// Get a Composition definition by ID
    Get {
        /// Composition ID
        id: String,
    },
    /// Create a new Composition definition (reads JSON from stdin)
    Create {
        /// Package boundary path (omit for primary package, pass path for sub-package)
        #[arg(long)]
        package: Option<String>,
    },
    /// Update a Composition definition (reads full JSON from stdin)
    Update {
        /// Composition ID
        id: String,
    },
    /// Delete a Composition definition by ID
    Delete {
        /// Composition ID
        id: String,
    },
    /// Move a Composition to a position in its package's composition list. Clients open a
    /// repository on position 0, so this makes a composition the front door. Changes only
    /// the order.
    Move {
        /// Composition ID
        id: String,
        /// 0-based position in the package's composition list
        #[arg(long)]
        position: usize,
    },
    /// List Compositions whose rootTypeRefs match the root instance type of a container
    #[command(name = "list-for-container")]
    ListForContainer {
        /// Container ID
        container_id: String,
    },
    /// List Compositions that show a container or an instance (type-bound or fixed
    /// container-subset sections), without rendering
    #[command(name = "shown-in")]
    ShownIn {
        /// Container ID or instance ID
        target_id: String,
    },
}

#[derive(Subcommand)]
pub enum FieldCommand {
    /// List field definitions
    List {
        /// Filter by namespace
        #[arg(long)]
        namespace: Option<String>,
        /// Filter by package boundary path (omit for primary package, pass path for sub-package)
        #[arg(long)]
        package: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Get a field definition by ID
    Get {
        /// Field definition ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Create a new field definition (reads JSON from stdin)
    Create {
        /// Package boundary path (omit for primary package, pass path for sub-package)
        #[arg(long)]
        package: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Update an existing field definition by ID (reads full field JSON from stdin)
    Update {
        /// Field definition ID
        id: String,
    },
    /// Delete a field definition by ID
    Delete {
        /// Field definition ID
        id: String,
    },
}

#[derive(Subcommand)]
pub enum TypeCommand {
    /// List type definitions
    List {
        /// Filter by namespace
        #[arg(long)]
        namespace: Option<String>,
        /// Filter by package boundary path (omit for primary package, pass path for sub-package)
        #[arg(long)]
        package: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Get a type definition by ID
    Get {
        /// Type definition ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Create a type definition (reads JSON from stdin)
    Create {
        /// Package boundary path (omit for primary package, pass path for sub-package)
        #[arg(long)]
        package: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Update an existing type definition by ID (reads full type JSON from stdin)
    Update {
        /// Type definition ID
        id: String,
    },
    /// Delete a type definition by ID
    Delete {
        /// Type definition ID
        id: String,
        /// Version to delete (defaults to latest)
        #[arg(long)]
        version: Option<u32>,
    },
    /// Emit a draft-07 JSON Schema for a record's fieldValues of this Type
    Schema {
        /// Type definition ID
        id: String,
        /// Type version (defaults to latest)
        #[arg(long)]
        type_version: Option<u32>,
    },
    /// List every Type that transitively extends this one (ext:type-inheritance)
    Subtypes {
        /// Type definition ID
        id: String,
        /// Also list the Type itself
        #[arg(long)]
        include_self: bool,
    },
    /// Project this Type into a standard JSON Schema 2020-12 definition schema
    /// (RFC-035). Distinct from `type schema`, which emits the editor-facing
    /// draft-07 + `x-srs-*` projection.
    JsonSchema {
        /// Type definition ID
        id: String,
        /// Type version (defaults to latest)
        #[arg(long)]
        type_version: Option<u32>,
    },
}

#[derive(Subcommand)]
pub enum SchemaCommand {
    /// Emit the generated-schema bundle envelope (RFC-035 Change H) for the
    /// named meta-model entities, stamped with the repository's dataModelRevision.
    Generate {
        /// Type name to emit; repeat for several. Defaults to `field` and `type`.
        #[arg(long = "entity")]
        entities: Vec<String>,
    },
    /// Project the repository into relational SQL (srs-rust#1603): one table per
    /// Type from the packages, plus the fixed instance/relation/container tables.
    /// A derived, rebuildable projection — never a store the files are loaded from.
    Sql {
        /// Also emit INSERT statements for every record, note, relation and
        /// container entry.
        #[arg(long)]
        data: bool,
    },
}

#[derive(Subcommand)]
pub enum RecordCommand {
    /// List records, optionally filtered by type (namespace/name format). Omit --type to list all records.
    List {
        /// Type filter (namespace/name format, e.g. com.example/my-type). Omit to list all records.
        #[arg(long = "type", visible_alias = "type-filter")]
        type_filter: Option<String>,
        /// Filter to only records that carry this tag key in their manifest index.
        #[arg(long)]
        tag: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Get a record by ID
    Get {
        /// Record instance ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Create a record (reads JSON from stdin)
    Create {
        /// Type filter (namespace/name format)
        #[arg(long = "type", visible_alias = "type-filter")]
        type_filter: String,
        /// Optional type version override (defaults to latest for namespace/name)
        #[arg(long)]
        version: Option<u32>,
        /// Output directory relative to repo root (defaults to records/tier-2)
        #[arg(long)]
        dir: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Update a record by ID (reads JSON from stdin). `fieldValues` replaces the
    /// stored set unless `"fieldValuesMode": "merge"` (JSON Merge Patch: unsent fields
    /// kept, null removes)
    Update {
        /// Record instance ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Validate a record input from stdin without persisting (editor preflight)
    Validate,
    /// Delete a record by ID
    Delete {
        /// Record instance ID
        id: String,
        /// Delete the record even though it is the target of inbound
        /// relations (e.g. a successor's `derived-from` edge), removing
        /// those relations with it. Without this flag, a record with inbound
        /// relations is refused rather than silently severing them
        /// (srs-rust#1025).
        #[arg(long)]
        cascade: bool,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Transition a record's lifecycle state (ext:lifecycle)
    Transition {
        /// Record instance ID
        #[arg(long)]
        id: String,
    },
    /// Create a successor record that supersedes or refines this one (ext:lifecycle).
    /// `relationType` in the stdin JSON is optional: omitted, it is derived from the
    /// predecessor's lifecycle `requiresRelation` (RFC-022 R6), or an error names the candidates.
    Successor {
        /// Record instance ID of the predecessor
        #[arg(long)]
        id: String,
    },
    /// Fork a record and its nested children into ONE container (derived-from the originals).
    /// The forks are swapped into ONE container (`--into <ID>`, or the global `--container <ID>`;
    /// giving both is fine only when they are the same container); every other container keeps
    /// the originals. `--into` appends the record to that container first when it is not a member.
    Fork {
        /// Record instance ID at the root of the arrangement subtree to fork
        id: String,
        /// Container to fork into (added there first if the record is not a member)
        #[arg(long)]
        into: Option<String>,
        /// Re-create the original's relations on the fork (never `derived-from`)
        #[arg(long, value_parser = ["none", "outgoing", "all"], default_value = "none")]
        carry_relations: String,
    },
    /// Duplicate a record as an independent successor (derived-from the source), recreating
    /// only the relations you select. The source keeps its place everywhere; `--into` (or the
    /// global `--container`) appends the copy to that container.
    Duplicate {
        /// Record instance ID to duplicate
        id: String,
        /// Container to add the copy to (appended; the source is not replaced)
        #[arg(long)]
        into: Option<String>,
        /// Recreate the source's relations on the copy by direction (never `derived-from`)
        #[arg(long, value_parser = ["none", "outgoing", "all"], default_value = "none")]
        carry_relations: String,
        /// Recreate this relation on the copy (repeatable; it must touch the source)
        #[arg(long = "relation-id")]
        relation_ids: Vec<String>,
        /// Limit `--carry-relations` to this relation type (repeatable)
        #[arg(long = "relation-type")]
        relation_types: Vec<String>,
    },
    /// Query allowed lifecycle transitions for a record (ext:lifecycle)
    AllowedTransitions {
        /// Record instance ID
        #[arg(long)]
        id: String,
    },
    /// List attachments linked to a record
    Attachments {
        /// Record instance ID
        #[arg(long)]
        id: String,
    },
    /// Tag management commands for tier-2 records
    #[command(subcommand)]
    Tag(RecordTagCommand),
}

#[derive(Subcommand)]
pub enum RecordTagCommand {
    /// Add a tag to a tier-2 record
    Add {
        /// Record instance ID
        id: String,
        /// Tag key to add (e.g. construct:field, concern:lifecycle)
        tag: String,
    },
    /// Remove a tag from a tier-2 record
    Remove {
        /// Record instance ID
        id: String,
        /// Tag key to remove
        tag: String,
    },
    /// List all distinct tags used across tier-2 records, with record counts
    List,
}

#[derive(Subcommand)]
pub enum RelationCommand {
    /// List relations
    List {
        /// Filter by source instance ID
        #[arg(long)]
        source: Option<String>,
        /// Filter by target instance ID
        #[arg(long)]
        target: Option<String>,
        /// Filter by relation type
        #[arg(long = "type")]
        relation_type: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// List an instance's relation neighbours, paged (id, label, type — never the record)
    Neighbours {
        /// Instance ID (Record or Note)
        id: String,
        /// Only edges of this relation type
        #[arg(long = "type")]
        relation_type: Option<String>,
        /// Only edges in this direction relative to the instance: out | in (default: both)
        #[arg(long)]
        direction: Option<srs_repository::context_query_service::EdgeDirection>,
        /// Maximum edges to return (default: all; `total` always counts every match)
        #[arg(long)]
        limit: Option<usize>,
        /// Number of edges to skip, after the deterministic sort
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Walk the relation graph n hops from one or more instances, grouped by the arriving
    /// relation type, each hit with the shortest path's last step (`via`). Bounded: hops are
    /// clamped to 6 and `--limit` to 1000 (default 200).
    Reach {
        /// Start instance IDs (Record or Note)
        #[arg(required = true)]
        ids: Vec<String>,
        /// How many hops to walk (default 1, at most 6)
        #[arg(long)]
        max_hops: Option<usize>,
        /// Only walk edges of this relation type key (repeatable; default: any)
        #[arg(long = "type")]
        relation_type: Vec<String>,
        /// Only walk edges whose relation type is in this category (repeatable)
        #[arg(long = "category", value_name = "CATEGORY", value_parser = clap::value_parser!(srs_core::types::relation_type_definition::RelationTypeCategory))]
        category: Vec<srs_core::types::relation_type_definition::RelationTypeCategory>,
        /// Do not walk edges whose relation type is in this category (repeatable)
        #[arg(long = "exclude-category", value_name = "CATEGORY", value_parser = clap::value_parser!(srs_core::types::relation_type_definition::RelationTypeCategory))]
        exclude_category: Vec<srs_core::types::relation_type_definition::RelationTypeCategory>,
        /// Only walk edges in this direction: out | in (default: both)
        #[arg(long)]
        direction: Option<srs_repository::context_query_service::EdgeDirection>,
        /// Return only instances of this record type, `namespace/name` (repeatable); the walk
        /// still goes through other instances
        #[arg(long = "record-type")]
        record_type: Vec<String>,
        /// Maximum instances to return (default 200, at most 1000)
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Create a relation (reads JSON from stdin)
    Create {
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Get a relation by ID
    Get {
        /// Relation ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Delete a relation by ID
    Delete {
        /// Relation ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Insert an instance into a `precedes` chain, chain-local (reads JSON from
    /// stdin: `{ "instanceId", "afterId" | "beforeId" }`, srs-rust#1124)
    ChainInsert,
    /// Remove an instance from its `precedes` chain, reconnecting its neighbours
    /// (reads JSON from stdin: `{ "instanceId" }`, srs-rust#1124)
    ChainRemove,
    /// Move an instance to a new position in a `precedes` chain, chain-local, in
    /// one batch (reads JSON from stdin: `{ "instanceId", "afterId" | "beforeId" }`,
    /// srs-rust#1124)
    ChainMove,
}

#[derive(Subcommand)]
pub enum ProtocolCommand {
    /// List protocol definitions
    List {
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Get a protocol definition by ID
    Get {
        /// Protocol instance ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// List stages for a protocol
    Stages {
        /// Protocol instance ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Validate a protocol definition
    Validate {
        /// Protocol instance ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Export a protocol definition to portable JSON
    Export {
        /// Protocol instance ID
        id: String,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Create a new protocol definition (reads JSON from stdin)
    Create {
        /// Target sub-package path, e.g. "package/ext". Defaults to primary package.
        #[arg(long)]
        package: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Import a protocol definition (reads JSON from stdin; alias for `create`)
    Import {
        /// Target sub-package path, e.g. "package/ext". Defaults to primary package.
        #[arg(long)]
        package: Option<String>,
        /// Deprecated: JSON output is now the default (no-op)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Update a protocol definition (full replace; reads JSON from stdin)
    Update {
        /// Protocol ID (Protocol.id)
        id: String,
    },
    /// Delete a protocol definition
    Delete {
        /// Protocol instance ID
        id: String,
    },
    /// Find the first protocol whose target type matches the given type ID
    FindByTargetType {
        /// Type ID to match against Protocol.targetType
        #[arg(long, name = "type-id")]
        type_id: String,
    },
    /// Protocol run management commands (ext:protocol execution)
    #[command(subcommand)]
    Run(ProtocolRunCommand),
}

#[derive(Subcommand)]
pub enum ProtocolRunCommand {
    /// Create a new protocol run (reads JSON from stdin)
    Create,
    /// Advance a protocol run to a new stage (reads JSON from stdin)
    Advance,
    /// Get a protocol run by ID
    Get {
        /// Protocol run ID
        run_id: String,
    },
    /// List protocol runs, optionally filtered
    List {
        /// Filter by protocol ID
        #[arg(long = "protocol-id")]
        protocol_id: Option<String>,
        /// Filter by container ID
        #[arg(long = "container-id")]
        container_id: Option<String>,
        /// Filter by status (Active, Completed, Abandoned)
        #[arg(long)]
        status: Option<String>,
    },
    /// Mark a protocol run as completed
    Complete {
        /// Protocol run ID
        run_id: String,
    },
    /// Mark a protocol run as abandoned
    Abandon {
        /// Protocol run ID
        run_id: String,
    },
}

#[derive(Subcommand)]
pub enum BlueprintCommand {
    /// List blueprint definitions
    List,
    /// Get a blueprint definition by ID
    Get {
        /// Blueprint definition ID (UUID)
        id: String,
    },
    /// Create a new blueprint definition (reads JSON from stdin)
    Create {
        /// Target sub-package path, e.g. "package/ext". Defaults to primary package.
        #[arg(long)]
        package: Option<String>,
    },
    /// Update an existing blueprint definition (reads JSON from stdin)
    Update {
        /// Blueprint definition ID (UUID)
        id: String,
    },
    /// Delete a blueprint definition by ID
    Delete {
        /// Blueprint definition ID (UUID)
        id: String,
    },
    /// Validate a blueprint definition
    Validate {
        /// Blueprint definition ID (UUID)
        id: String,
    },
    /// List the relation structure declared by a blueprint
    Structure {
        /// Blueprint definition ID (UUID)
        id: String,
    },
    /// Emit a nested draft-07 JSON Schema for a whole multi-record document declared by this Blueprint
    Schema {
        /// Blueprint definition ID (UUID)
        id: String,
    },
    /// Compose full layered guidance context (aiGuidance + fields + protocol) for a Blueprint
    Brief {
        /// Blueprint definition ID (UUID)
        id: String,
    },
}

#[derive(Subcommand)]
pub enum RenderCommand {
    /// Render a Composition
    Composition {
        /// Composition UUID
        #[arg(long = "view")]
        view: String,
        /// Optional render format override (markdown, text, adoc, html, json)
        #[arg(long = "view-format")]
        view_format: Option<String>,
        /// Optional named theme variant defined on the Composition
        #[arg(long = "theme-variant")]
        theme_variant: Option<String>,
        /// Optional instance UUID: scopes ContainerSubset sections to this single record,
        /// producing a per-record export document
        #[arg(long)]
        instance: Option<String>,
        /// Instance UUID to drop from ContainerSubset sections (repeatable); in an arranged
        /// section its descendants move up one level (RFC-043 promoting removal)
        #[arg(long = "exclude")]
        exclude: Vec<String>,
        /// Render only one section: a 0-based position or a section title (decision 83b841f1)
        #[arg(long)]
        section: Option<String>,
        /// Write `<!-- id:<instanceId> -->` after each record and note heading (`// id:` in adoc; none in text)
        #[arg(long = "emit-ids")]
        emit_ids: bool,
        /// Optional output file path for rendered content
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Export a record as a shareable ZIP bundle (rendered view + attachments)
    ExportBundle {
        /// Composition UUID
        #[arg(long = "view")]
        view: String,
        /// Record instance UUID
        #[arg(long)]
        instance: String,
        /// Output file path for the ZIP bundle
        #[arg(long)]
        output: PathBuf,
    },
    /// Export a container as a Google Open Knowledge Format folder bundle
    OkfBundle {
        /// Container ID to export
        #[arg(long = "container")]
        container_id: String,
        /// Output directory path for the OKF bundle
        #[arg(long)]
        output: PathBuf,
    },
    /// Render markdown read from stdin to safe HTML (pure; needs no repository)
    Markdown {
        /// Render each image as its alt text instead of an <img> (srs-rust#1606)
        #[arg(long)]
        no_images: bool,
    },
}

#[derive(Subcommand)]
pub enum PackageCommand {
    /// List package boundaries (primary + declared sub-packages)
    List,
    /// Create a new sub-package boundary
    Create {
        /// Package UUID
        #[arg(long = "id")]
        id: String,
        /// Package namespace (e.g. com.example)
        #[arg(long)]
        namespace: String,
        /// Package name (kebab-case)
        #[arg(long)]
        name: String,
        /// Package version (semver, e.g. 1.0.0)
        #[arg(long, default_value = "1.0.0")]
        version: String,
        /// Boundary path relative to repo root (e.g. package/my-ext)
        #[arg(long = "path")]
        boundary_path: String,
    },
    /// Import a pre-existing local directory as a package boundary
    Import {
        /// Path relative to repo root of a directory containing a package.json
        #[arg(long = "path")]
        path: String,
        /// Import mode: upstream-tracked (default), local-copy, or local-fork
        #[arg(long, default_value = "upstream-tracked")]
        mode: String,
    },
    /// Install an external package directory, or a `.srspkg` Package Bundle
    /// (`--bundle`), into this repository (one-shot copy)
    Install {
        /// Filesystem path of the source package directory (contains package.json)
        #[arg(required_unless_present = "bundle", conflicts_with = "bundle")]
        source_dir: Option<String>,
        /// Install from a `.srspkg` Package Bundle file instead of a directory
        #[arg(long)]
        bundle: Option<PathBuf>,
        /// Target boundary path relative to repo root (default: packages/<package-name>)
        #[arg(long)]
        boundary: Option<String>,
        /// Fail (before writing anything) on same-key/different-UUID conflicts
        /// instead of skipping the conflicting definitions
        #[arg(long)]
        strict: bool,
    },
    /// Upgrade an installed package boundary from a newer `.srspkg` Package Bundle
    /// (new definitions and versions installed alongside; a clean same-version
    /// definition is overwritten, a locally edited one is reported and kept;
    /// nothing is deleted; records are never touched)
    Upgrade {
        /// The `.srspkg` Package Bundle file
        #[arg(long)]
        bundle: PathBuf,
        /// Compute and print the plan without writing anything
        #[arg(long)]
        dry_run: bool,
        /// The installed boundary to upgrade (default: the one installed with the bundle's packageId)
        #[arg(long)]
        boundary: Option<String>,
        /// An earlier published `.srspkg` of the same package, as proof that an installed
        /// definition with no reference copy is unedited (repeatable)
        #[arg(long = "prior-bundle")]
        prior_bundle: Vec<PathBuf>,
        /// Definition id to replace although nothing proves it clean (repeatable); matches
        /// every version of that id; only a no-reference-copy conflict is adoptable (any
        /// unknown local edit is overwritten), never a local-edit or key-collision
        #[arg(long)]
        adopt: Vec<String>,
    },
    /// Export a package boundary as a deterministic `.srspkg` Package Bundle
    /// (ADR-050). The reported sha256 is `sha256:<64 lowercase hex>` of the file;
    /// pass a fixed `--published-at` for a reproducible hash.
    Export {
        /// Boundary path (omit for primary package)
        #[arg(long)]
        selector: Option<String>,
        /// Output file path for the `.srspkg`
        #[arg(long)]
        output: PathBuf,
        /// RFC 3339 `publishedAt` (default: now); part of the bytes
        #[arg(long)]
        published_at: Option<String>,
        /// Optional `publisher` text
        #[arg(long)]
        publisher: Option<String>,
        /// Optional `homepage` URL
        #[arg(long)]
        homepage: Option<String>,
        /// `bundled` (default) carries the reference closure; `standalone` only the
        /// package's own definitions (both list every reached definition in `dependencyRefs`)
        #[arg(long, default_value = "bundled", value_parser = |s: &str| s.parse::<srs_repository::package_bundle::BundleMode>())]
        mode: srs_repository::package_bundle::BundleMode,
    },
    /// Update package boundary metadata (namespace, name, or version)
    Update {
        /// Boundary path (omit for primary package)
        #[arg(long = "selector")]
        selector: Option<String>,
        /// New namespace
        #[arg(long)]
        namespace: Option<String>,
        /// New name
        #[arg(long)]
        name: Option<String>,
        /// New version
        #[arg(long)]
        version: Option<String>,
    },
    /// List all imported definitions with live divergence state
    Imports,
    /// Move a definition (every version of its id) to another package boundary, keeping its
    /// id; records and relations that use it stay valid. Refused for a definition an installed
    /// package tracks, or a target that is an installed package
    Move {
        /// Definition id (field, type, relation type, view, composition, ...)
        id: String,
        /// Target boundary path relative to the repo root (`package` for the primary package)
        #[arg(long)]
        to: String,
        /// Report what would move and write nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Package requirements (`packageDependencies`, RFC-044), keyed by packageId
    #[command(subcommand)]
    Dependency(PackageDependencyCommand),
    /// [Deprecated: use `package import` instead] Enable a local sub-package
    #[command(hide = true)]
    Enable {
        /// Relative path to the sub-package directory (e.g. package/spec-authoring-core)
        path: String,
    },
    /// [Deprecated: use `package import` instead] Disable a local sub-package
    #[command(hide = true)]
    Disable {
        /// Relative path to the sub-package directory (e.g. package/spec-authoring-core)
        path: String,
    },
}

#[derive(Subcommand)]
pub enum PackageDependencyCommand {
    /// List a package's requirements with each entry's check outcome
    List {
        /// Requiring package boundary path (omit for primary package)
        #[arg(long = "selector")]
        selector: Option<String>,
    },
    /// Add or replace the requirement on an installed package, by packageId.
    /// Labels (namespace/name) are filled from the installed package, never
    /// guessed. A legacy entry (no packageId) labelled like that package is
    /// rewritten only with --repair-legacy; without it the add is refused.
    Add {
        /// Requiring package boundary path (omit for primary package)
        #[arg(long = "selector")]
        selector: Option<String>,
        /// The required package's `id` (UUID)
        #[arg(long = "package-id")]
        package_id: String,
        /// Minimum SemVer 2.0.0 version, same compatibility band (RFC-044 [R3])
        #[arg(long)]
        version: String,
        /// Replace the legacy entry (no packageId) whose namespace/name equal
        /// the installed package's labels exactly with this packageId
        #[arg(long = "repair-legacy")]
        repair_legacy: bool,
    },
    /// Check a requirement list against the installed set before install
    /// (reads `{packageId?, packageDependencies: [...]}` JSON from stdin, e.g.
    /// a package bundle); each entry with its outcome. Never writes.
    Check,
    /// Remove the requirement on a packageId
    Remove {
        /// Requiring package boundary path (omit for primary package)
        #[arg(long = "selector")]
        selector: Option<String>,
        /// The required package's `id` (UUID)
        #[arg(long = "package-id")]
        package_id: String,
    },
}

#[derive(Args)]
pub struct TreeArgs {
    /// Start the tree from this instance ID (repeatable; omit to start from the root
    /// container's areas, bounded to them unless `--depth` is given)
    pub roots: Vec<String>,
    /// Start the tree from this instance ID (repeatable; omit to start from the root
    /// container's areas, bounded to them unless `--depth` is given)
    #[arg(long = "from", action = clap::ArgAction::Append)]
    pub from: Vec<String>,
    /// Edge type to follow for parent → child traversal (default: contains). Naming one
    /// starts the tree from every record no such edge targets, as before.
    #[arg(long = "relation-type")]
    pub relation_type: Option<String>,
    /// Maximum recursion depth (omit for unlimited)
    #[arg(long = "depth")]
    pub depth: Option<u32>,
    /// Only show records whose namespace/name matches this type (e.g. com.example/section)
    #[arg(long = "type")]
    pub type_filter: Option<String>,
}

/// Flags for `srs find` — the `ext:discovery` query axes. Container scope comes from
/// the global `--container`. Unspecified axes are wildcards.
#[derive(Args)]
pub struct FindArgs {
    /// Free-text recall-floor search over the record's text projection
    #[arg(long = "text")]
    pub text: Option<String>,
    /// Exact match on type, in canonical `namespace/name` form (e.g.
    /// com.example/section). Alias for `--type-namespace` + `--type-name`;
    /// takes precedence over them when both are given.
    #[arg(long = "type")]
    pub type_filter: Option<String>,
    /// Exact match on Record.typeId
    #[arg(long = "type-id")]
    pub type_id: Option<String>,
    /// Exact match on Record.typeNamespace
    #[arg(long = "type-namespace")]
    pub type_namespace: Option<String>,
    /// Exact match on Record.typeName
    #[arg(long = "type-name")]
    pub type_name: Option<String>,
    /// Tag predicate (repeatable; AND-conjunction — instance must carry all)
    #[arg(long = "tag", action = clap::ArgAction::Append)]
    pub tag: Vec<String>,
    /// Exact match on Record.lifecycleState (requires ext:lifecycle)
    #[arg(long = "lifecycle-state")]
    pub lifecycle_state: Option<String>,
    /// Inclusive multi-value lifecycleState filter (repeatable; OR semantics —
    /// RFC-012 Rev 11). Independent of --lifecycle-state; do not combine the two.
    #[arg(long = "lifecycle-states", action = clap::ArgAction::Append)]
    pub lifecycle_states: Vec<String>,
    /// Exclude records whose lifecycleState matches this value (repeatable; applied after --lifecycle-state)
    #[arg(long = "exclude-lifecycle-state", action = clap::ArgAction::Append)]
    pub exclude_lifecycle_state: Vec<String>,
    /// RFC-056 field filter as JSON (repeatable; all must hold), e.g.
    /// '{"fieldId":"<uuid>","range":{"from":"2026-08","to":"2026-08"}}'. One of in, notIn,
    /// range or missing per filter.
    #[arg(long = "field-filter", action = clap::ArgAction::Append)]
    pub field_filter: Vec<String>,
    /// Instance tier filter (0=Note, 2=Record — Tier 1/TypedRecord is retired,
    /// srs#448/rfc-decision-53635966, srs-rust#888).
    #[arg(long = "tier")]
    pub tier: Option<u8>,
    /// Maximum hits to return (default: all; `total` always counts every match)
    #[arg(long = "limit")]
    pub limit: Option<usize>,
    /// Number of hits to skip, after the deterministic sort
    #[arg(long = "offset", default_value_t = 0)]
    pub offset: usize,
    /// Order --text hits by BM25 relevance (fills `score`) instead of by instanceId
    #[arg(long = "rank")]
    pub rank: bool,
    /// How --text words combine: `all` (every word must occur) or `any` (any significant
    /// word, as a whole token; for questions typed as sentences; always ranked)
    #[arg(long = "match", value_name = "MODE", default_value = "all")]
    pub match_mode: srs_repository::discovery_service::MatchMode,
    /// Cap on `facets.byType` values (default 20; the rest are summed into `other`). 0 = every type
    #[arg(long = "by-type-limit")]
    pub by_type_limit: Option<usize>,
    /// Include `facets` (counts over the whole match set). Default: only with `--limit 0`,
    /// the repository map. `--facets false` drops them there too
    #[arg(long = "facets", value_name = "BOOL", num_args = 0..=1, default_missing_value = "true")]
    pub facets: Option<bool>,
    /// How much of each hit to return: `full` (default), `card` (id, uri, label, type, state,
    /// score, snippet) or `label` (id, uri, label, type, state)
    #[arg(long = "projection", value_name = "PROJECTION", default_value = "full")]
    pub projection: srs_repository::projection::Projection,
    /// Add the values of these Fields (`Field.name`, comma-separated) to each record hit as
    /// `fieldValues`, in any projection. A name no Field defines is a `find-field-unknown`
    /// warning in `diagnostics`
    #[arg(long = "fields", value_name = "NAMES", value_delimiter = ',')]
    pub fields: Option<Vec<String>>,
    /// More like this: instances similar to this instance (Record or Note id), ranked by BM25
    /// over its top-weighted terms, excluding itself. The other filters narrow the candidates;
    /// not combinable with --text.
    #[arg(long = "similar", value_name = "INSTANCE_ID", conflicts_with = "text")]
    pub similar: Option<String>,
}

#[derive(Subcommand)]
pub enum RegistryCommand {
    /// List entries from a registry catalog JSON file, with optional filtering
    List {
        /// Path to the registry catalog JSON file
        #[arg(long)]
        path: std::path::PathBuf,
        /// Filter by publisher domain (exact match)
        #[arg(long)]
        publisher: Option<String>,
        /// Filter by tag; repeat to require multiple tags (AND-conjunction)
        #[arg(long = "tag")]
        tags: Vec<String>,
    },
    /// Find package entries by package name (discovery: every version that matches)
    Get {
        /// Path to the registry catalog JSON file
        #[arg(long)]
        path: std::path::PathBuf,
        /// Package name to look up (e.g. com.example.governance)
        #[arg(long = "package-name")]
        package_name: String,
    },
}

pub fn dispatch(cli: Cli) -> Result<String> {
    // repo create targets explicit --repo or current dir; it must not require existing .srs.
    let location = match &cli.command {
        Commands::Repo(RepoCommand::Create { .. }) => {
            resolve_repo_for_create(cli.repo.clone(), cli.store)?
        }
        Commands::Repo(RepoCommand::Copy { .. }) | Commands::Repo(RepoCommand::Diff { .. }) => {
            match &cli.repo {
                Some(path) => RepositoryLocation {
                    path: path.clone(),
                    store: cli.store.unwrap_or_else(|| infer_store_from_location(path)),
                },
                None => RepositoryLocation {
                    path: std::env::current_dir()?,
                    store: cli.store.unwrap_or(StoreBackend::File),
                },
            }
        }
        // registry commands operate on standalone JSON files, not SRS repositories;
        // a placeholder location is needed to satisfy CliContext but is never used.
        Commands::Registry(_) => RepositoryLocation {
            path: std::path::PathBuf::from("."),
            store: StoreBackend::File,
        },
        // archive unpack creates a new repository at --target; it does not need an
        // existing source repository. The placeholder is never used by the handler.
        Commands::Archive(ArchiveCommand::Unpack { .. }) => RepositoryLocation {
            path: std::path::PathBuf::from("."),
            store: StoreBackend::File,
        },
        // mcp serve --registry serves the registry's repositories, not one found from cwd.
        Commands::Mcp(mcp::McpCommand::Serve {
            registry: Some(_), ..
        }) => RepositoryLocation {
            path: std::path::PathBuf::from("."),
            store: StoreBackend::File,
        },
        // render markdown is a pure stdin → HTML transform; no repository involved.
        Commands::Render(RenderCommand::Markdown { .. }) => RepositoryLocation {
            path: std::path::PathBuf::from("."),
            store: StoreBackend::File,
        },
        _ => resolve_repo(cli.repo.clone(), cli.store)?,
    };

    // Build context for command handlers
    let ctx = CliContext {
        repo: location.path,
        store: location.store,
        format: cli.format,
        pretty: cli.pretty,
        container_id: cli.container_id,
        actor: cli
            .actor
            .or_else(|| std::env::var("SRS_ACTOR").ok())
            .filter(|raw| !raw.trim().is_empty())
            .map(|raw| parse_actor_arg(&raw)),
    };

    match cli.command {
        Commands::Note(note_cmd) => note::dispatch(ctx, note_cmd),
        Commands::Instance(instance_cmd) => instance::dispatch(ctx, instance_cmd),
        Commands::Schema(schema_cmd) => schema::dispatch(ctx, schema_cmd),
        Commands::Repo(repo_cmd) => repo::dispatch(ctx, repo_cmd),
        Commands::Migrate(migrate_cmd) => migrate::dispatch(ctx, migrate_cmd),
        Commands::Tag(tag_cmd) => tag::dispatch(ctx, tag_cmd),
        Commands::RelationType(rt_cmd) => relation_type::dispatch(ctx, rt_cmd),
        Commands::Field(field_cmd) => field::dispatch(ctx, field_cmd),
        Commands::Type(type_cmd) => record_type::dispatch(ctx, type_cmd),
        Commands::Record(record_cmd) => record::dispatch(ctx, record_cmd),
        Commands::Relation(relation_cmd) => relation::dispatch(ctx, relation_cmd),
        Commands::Protocol(proto_cmd) => protocol::dispatch(ctx, proto_cmd),
        Commands::Blueprint(bp_cmd) => blueprint::dispatch(ctx, bp_cmd),
        Commands::Container(cmd) => container::dispatch(ctx, cmd),
        Commands::Render(cmd) => render::dispatch(ctx, cmd),
        Commands::Package(pkg_cmd) => package::dispatch(ctx, pkg_cmd),
        Commands::Theme(theme_cmd) => theme::dispatch(ctx, theme_cmd),
        Commands::View(view_cmd) => view::dispatch(ctx, view_cmd),
        Commands::Composition(dv_cmd) => composition::dispatch(ctx, dv_cmd),
        Commands::Vocabulary(vocab_cmd) => vocabulary::dispatch(ctx, vocab_cmd),
        Commands::Lifecycle(lc_cmd) => lifecycle::dispatch(ctx, lc_cmd),
        Commands::Term(term_cmd) => term::dispatch(ctx, term_cmd),
        Commands::Tree(args) => tree::dispatch(ctx, args),
        Commands::Find(args) => find::dispatch(ctx, args),
        Commands::Registry(registry_cmd) => registry::dispatch(ctx, registry_cmd),
        Commands::Context(ctx_cmd) => context::dispatch(ctx, ctx_cmd),
        Commands::Attachment(cmd) => attachment::dispatch(ctx, cmd),
        Commands::Archive(archive_cmd) => archive::dispatch(ctx, archive_cmd),
        Commands::Slice(cmd) => slice::dispatch(ctx, cmd),
        Commands::Mcp(mcp_cmd) => mcp::dispatch(ctx, mcp_cmd),
    }
}

/// A CLI-local argument or input check, classified `invalid-input` (ADR-053 rule 6).
pub(crate) fn invalid_input(message: impl Into<String>) -> anyhow::Error {
    srs_repository::error::RepositoryError::InvalidInput {
        message: message.into(),
    }
    .into()
}

/// A failed read or write of a caller-named path, classified `io` and prefixed with `what`.
pub(crate) fn io_failure(
    what: &str,
    path: &std::path::Path,
    source: std::io::Error,
) -> anyhow::Error {
    anyhow::Error::from(srs_repository::error::RepositoryError::Io {
        path: path.to_path_buf(),
        source,
    })
    .context(what.to_string())
}

/// A failed in-memory serialization of `what`, classified `serialize`.
pub(crate) fn serialize_failure(what: &str, source: serde_json::Error) -> anyhow::Error {
    srs_repository::error::RepositoryError::Serialize {
        path: std::path::PathBuf::from(what),
        source,
    }
    .into()
}
