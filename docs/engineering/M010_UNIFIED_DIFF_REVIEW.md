# M010 - Unified diff review and validation

## Objective

Validate model-proposed text patches before any future patch application stage.

## Initial implementation

The danai-patch crate parses bounded unified Git diffs and produces a review summary containing changed paths, hunk counts, additions, and deletions. It enforces:
- maximum patch bytes, file count, and hunk count;
- matching old/new paths and rejection of explicit create/delete operations;
- valid hunk headers and exact old/new line counts;
- typed policy authorization for every changed path;
- the plan step's path scopes, denied paths, and high-risk approval requirements.

## Unsupported changes

Binary patches, file creation/deletion, renames, copies, file-mode changes, submodules, quoted paths, and whitespace-containing paths are rejected. This intentionally narrow format avoids silently accepting patch features the review layer cannot yet inspect.

## Safety boundaries

- Patch content is treated as untrusted text.
- No repository files are read or written.
- The parser never invokes Git, a shell, or a model. It does not inspect the repository, so it cannot prove that a target path already exists; that must be checked by a future apply stage.
- Policy authorization is required for every changed file.
- Patch application remains disabled by default in the policy layer.
- A successful review is not proof that a patch compiles or is correct; the verification worker must run checks after a future isolated apply stage.

## Known limitations

This milestone validates and summarizes proposed patches; it does not generate patches, apply them, compute semantic diffs, inspect surrounding source context, or perform automatic conflict resolution. Paths containing whitespace or Git-quoted escape sequences are not supported.

## Verification

Tests cover valid hunk accounting, scoped authorization, parent traversal, high-risk approval, binary/rename/mode rejection, malformed hunk counts, sensitive paths, empty input, and size limits.
