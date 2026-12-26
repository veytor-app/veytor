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

The Enterprise API returns a `503` problem of type `service-unavailable` before
sending a pack in two cases. Its `detail` tells them apart:

| Cause | `detail` | What to do |
| --- | --- | --- |
| `VEYTOR_COMPLIANCE_EXPORT_DIR` or `VEYTOR_COMPLIANCE_EXPORT_MAX_BYTES` is missing or invalid, or `VEYTOR_COMPLIANCE_EXPORT_TIMEOUT_SECS` is invalid. | `Compliance export storage is not configured on this server.` | Set the variables and restart the server. At startup, one warning in the log names each variable to fix. |
| The volume is unusable or full, the byte budget is exhausted, or too many exports run at once. | `The server could not complete the request. Try again later.` | Check the volume, retry later, or request a smaller export. |

An EU AI Act export charges the shared verification quota after opening the
spool and writing the document prefix, so a server without export storage never
charges it. A response that runs past the download deadline is interrupted. Retry
from the beginning to obtain a complete JSON document.
