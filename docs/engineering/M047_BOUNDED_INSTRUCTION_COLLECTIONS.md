# M047 bounded repository instruction collections

`RepositoryInstructionSet` groups validated `RepositoryInstruction` records without interpreting their content.

- Each record is revalidated before collection.
- Paths are sorted to produce deterministic serialized collections.
- Duplicate paths and noncanonical persisted ordering are rejected.
- Collections are limited to 128 records and 4 MiB of aggregate UTF-8 content; each file remains limited to 1 MiB.
- Persisted JSON is capped at 25 MiB and validated after deserialization.
- Serialization validates the collection before writing it; malformed, oversized, tampered, duplicate, or noncanonical persisted data is rejected.

This is a data-integrity boundary only. It does not discover or read files, execute instructions, grant capabilities, approve tool calls, or enable skill execution. Repository content remains untrusted, and authorization stays with the existing policy and approval boundary.
