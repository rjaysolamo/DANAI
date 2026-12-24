# M047 untrusted repository instruction records

Repository instruction files are untrusted input, not executable configuration.

The `danai-repository::instruction` module provides a bounded, data-only record for
recognized files: `AGENTS.md`, `CLAUDE.md`, `.cursorrules`,
`.windsurfrules`, and `README` / `README.md`.

- Records preserve the original UTF-8 content without interpreting it.
- Paths must be relative, normalized slash-separated paths without traversal.
- Content is limited to 1 MiB per record.
- A domain-separated SHA-256 digest binds the path and exact content.
- Persisted records must be revalidated before use.
- Tests include hostile command-like text and prove it remains opaque data.

This is a data contract only. It does not discover files, execute commands, load
hooks, authorize tools, or make repository instructions trusted. Callers must
continue to route any later action through the existing policy and approval
boundaries. Reading or indexing a repository must remain side-effect free.
