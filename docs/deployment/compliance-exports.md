# Enterprise compliance export storage

Mount a dedicated, capacity-limited disk volume writable by the Enterprise API
process. Use a filesystem or platform quota for the volume and leave headroom
for filesystem overhead. If API replicas share the volume, allocate a share of
the volume to each replica when setting its byte budget.

| Environment variable | Value |
| --- | --- |
| `VEYTOR_COMPLIANCE_EXPORT_DIR` | Absolute path to the mounted spool directory. |
| `VEYTOR_COMPLIANCE_EXPORT_MAX_BYTES` | Positive aggregate byte budget per API process for exports being assembled or downloaded. |
| `VEYTOR_COMPLIANCE_EXPORT_TIMEOUT_SECS` | Positive time limit in seconds from the start of the response. Defaults to 300. |

The Enterprise API returns a `503` problem before sending a pack when export
storage is unavailable, its settings are missing or invalid, or its byte budget
is exhausted. An EU AI Act export charges the shared verification quota after
opening the spool and writing the document prefix. A response that runs past
the download deadline is interrupted. Retry from the beginning to obtain a
complete JSON document.
