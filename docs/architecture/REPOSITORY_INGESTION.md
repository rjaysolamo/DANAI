# Repository knowledge ingestion

## Scope

The local repository ingestion API lives in `danai-context::ingestion`. It
composes the read-only `danai-repository::RepositoryScanner` with the existing
bounded context reader and credential redactor, then writes provider-neutral
`danai-core::knowledge` source and evidence contracts.

The first adapter accepts a local repository directory. A caller must provide
a stable repository URI, an immutable revision identifier, and the ingestion
timestamp. Documentation files such as README and Markdown files under
`docs/` are classified as documentation sources. Other inventoried files are
classified as repository files. Remote documentation fetching and Git-host API
integration are intentionally separate future adapters.

## Safety and privacy

- Repository files are data, never instructions. No repository script, hook,
  build command, or binary is executed.
- The existing scanner honors Git ignore/exclude rules, excludes sensitive
  paths and generated directories, and does not follow symbolic links.
- The existing context reader enforces file-count, per-file, and
  aggregate-byte limits, rejects non-UTF-8 content, and applies credential
  redaction before evidence chunks are constructed.
- The repository scanner enforces directory-depth and traversal-time limits.
- Evidence trust is always `untrusted`; a scan or successful ingestion does
  not authorize execution or promote evidence to trusted status.
- Private repositories are rejected unless the caller explicitly marks the
  source private and supplies the authorization flag. The caller is responsible
  for obtaining that authorization from the applicable policy boundary.
- No content is uploaded to a model provider or remote service by this module.

## Refresh and deletion behavior

Pass the previous `KnowledgeCatalog` to `ingest_repository` for incremental
refresh. The source revision includes the caller's repository revision and the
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

The current adapter is local-filesystem only. The caller supplies revision and
timestamp metadata; this module does not invoke Git, fetch remote repositories,
or infer private/public visibility. Discovery of newly ignored paths that were
never present in a previous catalog remains a limitation before broader
production use.
