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
storage is unconfigured or its numeric settings are invalid, the byte budget is
exhausted, or the volume reports that it is full. A response that runs past the
download deadline is interrupted. Retry from the beginning to obtain a complete
JSON document.
