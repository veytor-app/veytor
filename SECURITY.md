# Security Policy

## Reporting a Vulnerability
**Do NOT open a public GitHub Issue for security vulnerabilities.**

Please report security issues privately using **GitHub Private Vulnerability Reporting** under the **Security** tab of this repository, or email `security@veytor.app`.

We aim to acknowledge reports within 48 hours and provide a remediation timeline within 5 business days.

## Scope & Commitments
- Multi-tenant isolation (`organization_id` and `business_unit_id` boundaries)
- Candidate PII protection and consent-first AI scoring (`ai_scoring_audit_logs`)
- Webhook signature validation (HMAC-SHA256 constant-time verification)
- Enterprise/Community license boundary enforcement
