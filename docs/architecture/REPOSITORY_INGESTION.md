# Repository knowledge ingestion

## Scope

The local repository ingestion API lives in `danai-context::ingestion`. It
composes the read-only `danai-repository::RepositoryScanner` with the existing
bounded context reader and credential redactor, then writes provider-neutral
`danai-core::knowledge` source and evidence contracts.

The local adapter accepts a source directory. A caller must provide a stable
source URI, an immutable revision identifier, and the ingestion timestamp.

- `ingest_repository` uses the bounded discovery scanner and honors Git ignore
  and exclude rules. It is suitable for local context discovery, but it is not
  a substitute for a version-control tracked-file inventory.
- `ingest_repository_for_paths` accepts a path allowlist from a trusted
  source-control metadata adapter. Explicitly tracked files remain eligible
  even when a Git ignore rule matches them. Paths are normalized and checked
  for traversal, symlinks, sensitive names, and root escape.
- `ingest_configured_documentation` accepts an explicitly configured local
  documentation root and a Markdown/README path allowlist. The caller assigns
  the stable documentation URI and revision. This supports checked-out
  documentation snapshots without fetching remote content.

The repository crate validates and scans allowlisted paths, but does not run
Git or obtain credentials. A trusted caller remains responsible for obtaining
the tracked path list and revision from its version-control adapter. Remote
documentation fetching and Git-host API integration are separate adapters.

## Safety and privacy

- Repository files are data, never instructions. No repository script, hook,
  build command, or binary is executed.
- Discovery mode honors Git ignore/exclude rules. Explicit tracked-path mode
  uses only the caller's allowlist and does not drop tracked files merely
  because they match an ignore rule. Both modes exclude sensitive paths and
  generated directories and reject symbolic links and paths escaping the root.
- The context reader enforces file-count, per-file, aggregate-byte, depth, and
  elapsed-time budgets; it rejects non-UTF-8 and binary-control content.
- Credential redaction occurs before evidence chunks enter the knowledge
  catalog. The catalog serialization test verifies that a known secret is not
  present in persisted JSON.
- Evidence trust is always `untrusted`; a scan or successful ingestion does
  not authorize execution or promote evidence to trusted status.
- Private repositories are rejected unless the caller supplies a
  `PrivateSourceAuthorization` capability issued by `danai-policy`. Private
  reads are disabled by default and require both repository reads and the
  dedicated private-source policy setting.
- No content is uploaded to a model provider or remote service by this module.

## Refresh and deletion behavior

Pass the previous `KnowledgeCatalog` to any ingestion entry point for
incremental refresh. The source revision includes the caller's repository revision and the
raw file content hash. Re-ingesting the same revision and content is
idempotent. Changed content creates a new source revision and marks the prior
revision stale. A physically removed file becomes a deleted tombstone while
its prior evidence remains linked for downstream deletion propagation.

Files excluded by scanner policy are reported as ignored when a prior catalog
contains that path. Existing evidence is tombstoned so excluded material is no
longer active. Binary, oversized, unreadable, and aggregate-budget-exceeded
files have explicit outcomes; any previously indexed revision is retained as
stale rather than silently treated as current.

## Current limits

The default context budget is 64 files, 16 KiB per file, and 128 KiB total.
Hard limits are 128 files, 64 KiB per file, and 512 KiB total, with a maximum
directory depth of 128. The repository scanner also applies its own file,
depth, and elapsed-time bounds. Traversal checks the time budget between
walker entries and surfaces a truncated inventory in the ingestion report; it
cannot preempt an individual operating-system filesystem call.

The adapters are local-filesystem only. The caller supplies revision and
timestamp metadata; this module does not invoke Git, fetch remote repositories,
or infer private/public visibility. The explicit path adapter can ingest
tracked files only when the caller supplies a complete, trusted VCS inventory.
Discovery mode cannot distinguish an untracked file from a tracked file by
itself. Newly ignored paths that were never present in a previous catalog are
not emitted as per-file ignored outcomes. Private-source authorization is enforced through a policy-issued capability;
callers must obtain that capability from the configured policy boundary.


## Desktop public repository adapter

The DANAI desktop adapter currently supports public GitHub and GitLab HTTPS repositories. It performs a shallow, single-branch clone with submodules disabled into a private temporary directory. Git hooks, system/global Git configuration, terminal prompts, and Git LFS smudging are disabled. Git runs with inherited repository/configuration environment overrides removed and local/ext protocols disabled.

The clone worker enforces a 90-second deadline and monitors its temporary workspace every 10 milliseconds. The workspace is rejected when regular-file bytes exceed 64 MiB, the file count exceeds 4,096, or the directory-entry count exceeds 16,384. Exceeding a budget or cancelling the fetch terminates and reaps the Git child; the temporary directory is removed by RAII cleanup on success, error, timeout, budget rejection, or cancellation. This is a cross-platform monitored workspace ceiling, not an operating-system disk quota or an exact network-wire byte limiter: a write burst can occur between samples. A future transport-level byte limiter would be required to guarantee an exact cap on bytes received from the remote server.

The adapter reuses `danai-context::build_repository_context` with a 48-file, 12 KiB-per-file, 48 KiB aggregate, depth-48, 10-second budget. The resulting redacted snapshot and immutable commit ID are held in memory for the active desktop session. Repository source is attached to a model request only when both the OpenAI processing control and the separate repository-context sharing control are enabled. Policy authorization is checked per file before the OpenAI request. Source files and Git-hosted metadata are untrusted data and are never executed.

This public-fetch adapter does not authenticate private repositories. GitHub/GitLab OAuth, private repository authorization, secure account-token storage, and account disconnect/revocation remain separate work. Secret detection is heuristic; users must review repository-sharing consent before sending source to an external provider.
