// Generated from openapi/openapi.json by `pnpm --dir frontend generate:api`. Do not edit by hand.

export interface paths {
    "/healthz": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Liveness: the process is up.
         * @description Checks no dependency.
         */
        get: operations["getLiveness"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/mcp": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Call the MCP server.
         * @description One JSON-RPC 2.0 message per request (Streamable HTTP, stateless). Authenticate with an MCP
         *     key in `Authorization: Bearer`, or with a session. Methods: `initialize`,
         *     `notifications/initialized`, `ping`, `tools/list`, and `tools/call`. The tools are in
         *     `openapi/mcp-tools.json`. At most 120 `tools/call` requests per minute per key or user.
         */
        post: operations["mcp"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/openapi.json": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * This OpenAPI document.
         * @description The same bytes as `ats-api openapi` prints and the committed `openapi/openapi.json`.
         */
        get: operations["getOpenApiDocument"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/readyz": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Readiness: the database, the migrations, and the object store are ready.
         * @description The checks run concurrently, each with its own timeout. `storage` runs when configured.
         */
        get: operations["getReadiness"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/ai-audit-logs": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The AI audit log.
         * @description Needs `privacy.read`. Newest first, `limit` per page (default 50, at most 100); pass
         *     `next_cursor` back as `cursor` for the next page. Filters on a candidate or a business unit of
         *     another organization return no entries.
         */
        get: operations["listAiAuditLogs"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/ai-audit-logs/verify": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Verify the AI audit chain.
         * @description Recomputes the organization's hash chain in `chain_seq` order and checks its end against the
         *     chain head, then records `ai_audit.chain_verified`. Needs `privacy.manage` (owner and admin
         *     users; never an API key). At most 5 runs per organization per hour: the next run answers
         *     `429` with `Retry-After` until the hour ends, and records nothing.
         *     It never checks `input_digest` against anything: the inputs are not stored.
         */
        post: operations["verifyAiAuditLogs"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/analytics/dashboards/{dashboard}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description The widgets of a recruiting dashboard, computed from live data. Requires analytics.read in every included business unit; talent_privacy requires privacy.read and covers the whole organization. */
        get: operations["getAnalyticsDashboard"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/analytics/drilldown": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description The applications behind a funnel bar or a breakdown cell, with the dashboard's own filters. Requires analytics.read and applications.read in every included business unit. */
        get: operations["getAnalyticsDrilldown"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/api-keys": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List API keys.
         * @description Every key of the organization, newest first, revoked and expired ones included. Never the key
         *     itself: the display prefix `tlv_<key_id>` identifies it. Needs `api_keys.manage`.
         */
        get: operations["listApiKeys"];
        put?: never;
        /**
         * Create an API key.
         * @description Returns the full key `tlv_<key_id>_<secret>` in this response only. Its grant is
         *     organization-wide `admin`, or `recruiter`, `hiring_manager`, or `interviewer` in one business
         *     unit. Both editions accept the same roles. Needs `api_keys.manage`, which keys never hold.
         */
        post: operations["createApiKey"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/api-keys/{api_key_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /**
         * Revoke an API key.
         * @description Idempotent: revoking a
         *     revoked key changes nothing and still answers `204`. Needs `api_keys.manage`.
         */
        delete: operations["revokeApiKey"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/audit-logs": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The compliance audit trail.
         * @description Needs `privacy.read`. Newest first, `limit` per page (default 50, at most 100); pass
         *     `next_cursor` back as `cursor` for the next page.
         */
        get: operations["listAuditLogs"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/auth/password-reset": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Request a password reset link.
         * @description When the organization has an active user with this email, a single-use link to
         *     `/auth/reset-password` that works for one hour is emailed, and any earlier link stops
         *     working. At most 3 links per organization and email per hour. The response is the same
         *     `202` in every case. The request must carry `Origin` equal to the public origin.
         */
        post: operations["requestPasswordReset"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/auth/password-reset/confirm": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Set a new password with a reset link.
         * @description The link works once. Every session of the user ends; the user is not signed in. The request
         *     must carry `Origin` equal to the public origin.
         */
        post: operations["confirmPasswordReset"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/auth/sessions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Sign in.
         * @description Organization slug, email, and password. On success the response sets the
         *     `__Host-talvoro_session` cookie (`HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`, no `Domain`).
         *     Every credential failure gets the same `401 invalid-credentials`. The request must carry
         *     `Origin` equal to the public origin.
         */
        post: operations["createSession"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/auth/sessions/current": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /**
         * Sign out.
         * @description Ends the current session and clears the cookie. Without a valid session it still returns
         *     `204` and clears the cookie. The request must carry `Origin` equal to the public origin.
         */
        delete: operations["deleteCurrentSession"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/auth/sso/callback": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** Complete a browser OIDC flow and redirect to the application. */
        get: operations["finishSso"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/auth/sso/start": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Begin an OIDC sign-in for an organization and allowed email domain. */
        post: operations["startSso"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List business units.
         * @description The units the caller can read, by name. Owners and admins see every unit; members see the
         *     units of their memberships. `include_archived=true` needs `business_units.manage`.
         */
        get: operations["listBusinessUnits"];
        put?: never;
        /**
         * Create a business unit.
         * @description Needs `business_units.manage`. A missing `currency_code` or `distance_unit` takes the
         *     default of the country's Country Pack; `tax_id` is validated and normalized by that pack.
         */
        post: operations["createBusinessUnit"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * A business unit.
         * @description Needs `business_unit.read` in the unit. An archived unit is visible only with
         *     `business_units.manage`.
         */
        get: operations["getBusinessUnit"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Update a business unit.
         * @description Needs `business_units.manage`. Any field may change; missing fields keep their values. A
         *     change of the country or of `retention_days` recomputes the retention date of the unit's
         *     candidates; a change of `retention_days` writes `business_unit.retention_changed` to the
         *     compliance audit trail.
         */
        patch: operations["updateBusinessUnit"];
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Read an application and its history. Requires applications.read. */
        get: operations["getPipelineApplication"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}/fit": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description The fit of one application. Requires applications.read. */
        get: operations["getApplicationFit"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}/fit/evaluate": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Ask for an application to be scored. Requires applications.manage. */
        post: operations["evaluateApplicationFit"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Move one application. Requires applications.manage. An API key never moves an application into or out of a stage of category rejected or hired: 422 validation-failed, code gate-required. */
        post: operations["movePipelineApplication"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}/offers": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description The application's offers, newest first. Requires offers.read. */
        get: operations["listApplicationOffers"];
        put?: never;
        /** @description Create a draft offer. Requires offers.manage. */
        post: operations["createOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}/resume-document": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        /**
         * Choose the resume document of an application.
         * @description Requires `applications.manage` and a signed-in user: an API key gets `403`.
         */
        put: operations["selectResumeDocument"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}/scorecards": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getApplicationScorecards"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}/screening-sessions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * An application's screening sessions, newest first.
         * @description Needs `screening.read` in the unit.
         */
        get: operations["listScreeningSessions"];
        put?: never;
        /**
         * Start a screening.
         * @description Needs `applications.manage` and `candidates.pii.read` in the unit. The session, its opening
         *     message, and the message's delivery are written together.
         */
        post: operations["startScreening"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}/screening/channels": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The channels that can reach the candidate of an application.
         * @description Needs `applications.manage` and `candidates.pii.read` in the unit.
         */
        get: operations["listScreeningChannels"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put: operations["setScorecardPanel"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["submitScorecard"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/archive": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Archive a business unit.
         * @description Needs `business_units.manage`. Archived units are hidden from the switcher and refuse new
         *     memberships; their data is kept. The unit's open jobs and career site go offline, no job's
         *     status changes, and pending applications can no longer be confirmed while the unit is
         *     archived. Archiving an archived unit changes nothing.
         */
        post: operations["archiveBusinessUnit"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List a business unit's candidates.
         * @description Needs `candidates.read` in the unit. Newest first, `limit` per page (default 50, at most
         *     100); pass `next_cursor` back as `cursor` for the next page. Anonymized candidates are left
         *     out unless `include_anonymized=true`.
         */
        get: operations["listCandidates"];
        put?: never;
        /**
         * Create a candidate.
         * @description Needs `candidates.manage` in the unit. A candidate has a name and at least one of four keys:
         *     `email`, `phone`, `tax_id` or `linkedin_url`. Each key is unique in the unit among candidates
         *     who are not anonymized. `retention_until` comes from the effective privacy profile of the
         *     unit's country and the candidate's `country_code`.
         */
        post: operations["createCandidate"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * A candidate.
         * @description Needs `candidates.read` in the unit.
         */
        get: operations["getCandidate"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Update a candidate.
         * @description Needs `candidates.manage` in the unit. Any field of `createCandidate` may change; missing
         *     fields keep their values. A change sets `last_activity_at` and recomputes `retention_until`;
         *     a request that changes nothing changes neither. An anonymized candidate never changes
         *     (`410`).
         */
        patch: operations["updateCandidate"];
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/applications": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Read a candidate's applications. Requires applications.read. */
        get: operations["listCandidateApplications"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/consents/{purpose}/withdrawal": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Record a consent withdrawal that arrived outside the portal.
         * @description Requires `privacy.manage`. The user states that they checked the person's identity. The
         *     withdrawal writes a `withdrawn` row with `source: staff_recorded` under the candidate's lock,
         *     so every consent guard refuses the purpose at once; withdrawing a purpose that is not active
         *     changes nothing and returns its state. There is no staff-recorded grant.
         */
        post: operations["recordCandidateConsentWithdrawal"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * A candidate's documents, newest first.
         * @description Requires `candidates.read`.
         */
        get: operations["listCandidateDocuments"];
        put?: never;
        /**
         * Upload a resume of a candidate.
         * @description Requires `candidates.manage`. A signed-in user's upload is accepted and parsed. An API key's
         *     upload waits for a person to review it, and is not parsed.
         */
        post: operations["uploadCandidateDocument"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/download": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * A signed URL that reads one document for 5 minutes.
         * @description Requires `candidates.read`, and a viewer who is not masked.
         */
        post: operations["downloadCandidateDocument"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/review": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Accept or reject a resume that waits for review.
         * @description Requires `candidates.manage` and a signed-in user: an API key gets `403`. Accepting a mailed-in
         *     document whose message named a job also creates the application, which requires
         *     `applications.manage`, or links the one the candidate has.
         */
        post: operations["reviewCandidateDocument"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/erasure": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Erase a candidate's personal data.
         * @description Needs `privacy.manage`, which only owner and admin users hold: no API key can erase. Without
         *     a legal hold, the candidate's personal data is erased at once (`completed`); under one, every
         *     consent is withdrawn at once and the erasure is `scheduled` for the end of the hold. Erasing
         *     again returns the same receipt. The candidate row stays, without personal data, so counts do
         *     not change.
         */
        post: operations["eraseCandidate"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Generate the same candidate data export for authorized staff. */
        post: operations["exportCandidate"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/phone-enrollment": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Enroll a candidate's phone.
         * @description Requires `privacy.manage`. The user states that they checked the person's identity and that the
         *     person holds the candidate's current phone, and names the `phone_revision` they saw: a revision
         *     that is no longer current answers `409 candidate.phone_changed` and records nothing. Otherwise
         *     the phone is enrolled, which lets a phone session opened after this point grant consent (a
         *     session opened before never does). The statement is recorded in the audit trail by user and
         *     `received_via`, never as text and never with the number.
         */
        post: operations["enrollCandidatePhone"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Record an outstanding privacy notice. Requires `candidates.manage` in the unit. */
        post: operations["recordCandidatePrivacyNotice"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-requests": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Record a privacy request that arrived by phone, in person, or by letter.
         * @description Requires `privacy.manage`. The user states that they checked the person's identity; with
         *     `phone_checked` the phone is enrolled too (`409 candidate.phone_changed` when the revision is
         *     stale, nothing recorded). The request is `open`, `requested_by: staff`, and its deadline counts
         *     from `received_on`.
         */
        post: operations["recordCandidatePrivacyRequest"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/recovery-code": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Send a recovery code to a candidate's phone, so the candidate can sign in again.
         * @description Requires `privacy.manage`. The request is the identity check: the user states that they checked
         *     the person and that the person holds the candidate's current phone, and names the
         *     `phone_revision` they saw. A revision that is no longer current answers
         *     `409 candidate.phone_changed` and nothing is recorded or sent. Otherwise the phone is enrolled,
         *     a code is created, and a message with the code and a link to the recovery page is sent after
         *     the response. The candidate's earlier recovery codes end only when this one is recorded as
         *     sent. It spends the recovery lane only. To exercise a right instead, record a request.
         */
        post: operations["sendCandidateRecoveryCode"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * A candidate's resume parses, newest first.
         * @description Requires `candidates.read`.
         */
        get: operations["listResumeParses"];
        put?: never;
        /**
         * Parse a resume document again.
         * @description Requires `candidates.manage`.
         */
        post: operations["createResumeParse"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses/{parse_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * One resume parse, with the text read from the document and the profile.
         * @description Requires `candidates.read`. The profile, and a photo's text and warnings, are null without
         *     the AI consent they were made under.
         */
        get: operations["getResumeParse"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/career-site": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The unit's career site settings.
         * @description Requires a user session with career_site.manage.
         */
        get: operations["getCareerSiteSettings"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Sets the public address of the unit's career site.
         * @description Requires a user session with career_site.manage.
         */
        patch: operations["updateCareerSiteSettings"];
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/career-site/revisions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The unit's revisions, newest first, without their documents.
         * @description Requires a user session with career_site.manage.
         */
        get: operations["listCareerSiteRevisions"];
        put?: never;
        /**
         * Stores a document edited by hand as a new draft.
         * @description Requires a user session with career_site.manage.
         */
        post: operations["saveCareerSiteRevision"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/career-site/revisions/generate": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Writes a new draft from a prompt: a whole site, or a change of the parent revision.
         * @description Requires a user session with career_site.manage.
         */
        post: operations["generateCareerSiteRevision"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * One revision with its document and prompt history.
         * @description Requires a user session with career_site.manage.
         */
        get: operations["getCareerSiteRevision"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}/publish": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Makes a revision the live one. Publishing an earlier revision is a rollback.
         * @description Requires a user session with career_site.manage.
         */
        post: operations["publishCareerSiteRevision"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/inbound-email": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Receive a mailed-in message.
         * @description For the unit's inbound relay key, or a caller with `candidates.manage`. Every attached resume
         *     waits for a person's review, and no application is created. The relay key's message must carry
         *     its server's `Authentication-Results` as the first header field, with an aligned DMARC pass.
         */
        post: operations["receiveInboundEmail"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List a business unit's jobs.
         * @description Needs `jobs.read` in the unit. Newest first, `limit` per page (default 50, at most 100);
         *     pass `next_cursor` back as `cursor` for the next page.
         */
        get: operations["listJobs"];
        put?: never;
        /**
         * Create a draft job.
         * @description Needs `jobs.manage` in the unit. A draft needs only a title. The location defaults to the
         *     unit's country and the currency to the unit's; the job gets one opening unless `openings`
         *     says otherwise. Records `job.created` in the audit trail, with the job's ID only.
         */
        post: operations["createJob"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * A job.
         * @description Needs `jobs.read` in the unit.
         */
        get: operations["getJob"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Update a draft job.
         * @description Needs `jobs.manage` in the unit. Any content field of `createJob` may change; missing fields
         *     keep their values, and the whole content is validated again. Only a `draft` changes.
         */
        patch: operations["updateJob"];
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Read a stage's next page. Requires applications.read. */
        get: operations["listPipelineApplications"];
        put?: never;
        /** @description Create a staff application. Requires applications.manage. */
        post: operations["createPipelineApplication"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Move applications in one transaction. Requires applications.manage. An API key never moves an application into or out of a stage of category rejected or hired: 422 validation-failed, code gate-required. One such item refuses the whole request. */
        post: operations["movePipelineApplications"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/approvals": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List a job's approvals.
         * @description Needs `jobs.read` in the unit. Every submission of the job, newest first, with who asked, who
         *     decided, and the approver's comment.
         */
        get: operations["listJobApprovals"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/approve": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Approve a submission.
         * @description Needs `jobs.approve` in the unit; an API key never holds it. Runs the readiness check and the
         *     guardrail again, then opens the job. The user who submitted the job gets `403
         *     self-approval-not-allowed`, except an organization owner, whose own approval is recorded as
         *     `self_approved`. Of two concurrent decisions exactly one succeeds; the other gets `409`.
         */
        post: operations["approveJob"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/architect": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Drafts a job proposal with the AI Job Architect.
         * @description Needs `jobs.manage` in the unit, and the job must be a `draft`. The brief and the job's
         *     fields go to the LLM gateway as delimited untrusted input; the proposal comes back in the
         *     job's language with normalized weights and its guardrail report. Nothing is stored on the
         *     job. Every call the gateway was reached for writes one `job.ai_draft_generated` audit row
         *     without the brief or proposal text (ADR 0005 §3).
         */
        post: operations["architectJob"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/close": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Close a job.
         * @description Needs `jobs.manage` in the unit. Moves a `draft` or `open` job to `closed`, which is final;
         *     every `open` opening becomes `cancelled`.
         */
        post: operations["closeJob"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/intake-drops": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * How many submissions to a job were dropped, and whether today's email ceiling was reached.
         * @description Requires `applications.read`.
         */
        get: operations["getJobIntakeDrops"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description The job's match settings. Requires jobs.read. */
        get: operations["getMatchSettings"];
        /** @description Replace the job's match settings. A change to the scoring settings scores its applications again, and is refused when expected_version is no longer the stored version; candidate_explanation_visible alone does not, and stays as stored when left out. Requires jobs.manage. */
        put: operations["updateMatchSettings"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        /**
         * Replace a draft job's openings.
         * @description Needs `jobs.manage` in the unit. The body is the job's whole set of openings afterwards, 1
         *     to 100: an entry with the `id` of one of the job's openings keeps it (with the given target
         *     start date), an entry without one adds an `open` opening, and an opening not listed is
         *     removed. A `filled` opening is never removed. Only a `draft` changes.
         */
        put: operations["replaceJobOpenings"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/cancel": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Cancel an opening.
         * @description Needs `jobs.manage` in the unit. Moves an `open` opening to `cancelled`, only while the job is
         *     `open`. A job left without an open opening becomes `filled` when another opening is filled,
         *     else `closed`.
         */
        post: operations["cancelJobOpening"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/fill": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Fill an opening.
         * @description Needs `jobs.manage` in the unit. Moves an `open` opening to `filled`, only while the job is
         *     `open`. When it was the job's last open opening, the job becomes `filled`.
         */
        post: operations["fillJobOpening"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/reopen": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Reopen a filled opening.
         * @description Needs `jobs.manage` in the unit. Moves a `filled` opening back to `open` (a hire that fell
         *     through), while the job is `open` or `filled`. A `filled` job becomes `open` again; its
         *     headcount was already approved.
         */
        post: operations["reopenJobOpening"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Read the live board. Requires applications.read. */
        get: operations["getPipelineBoard"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline/events": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The board's live stream of `text/event-stream` frames (spec §7.10,
         *     ADR 0009). It is authorized like the board read, accepts cookie sessions
         *     only, and re-checks its authorization every check interval without touching
         *     the session.
         * @description Stream the board's live events. Requires applications.read. Cookie sessions only: an API key answers 403.
         */
        get: operations["getPipelineEvents"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/ranking": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description The job's applications ranked by score, with those not scored listed apart. `weights` previews a ranking and stores nothing. Requires applications.read. */
        get: operations["getJobRanking"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * The caller's link to an open job: the one they have, or a new one.
         * @description Requires a user session with `referrals.create`.
         */
        post: operations["createReferralLink"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/reject": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Reject a submission.
         * @description Needs `jobs.approve` in the unit; an API key never holds it. Returns the `pending_approval`
         *     job to `draft`. The comment is required, and it is visible in the approvals list.
         */
        post: operations["rejectJob"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * A job's screening questions.
         * @description Needs `jobs.read` in the unit. Besides the questions, `compliance` holds the legal guardrail's
         *     findings on them.
         */
        get: operations["getScreeningQuestions"];
        /**
         * Save a job's screening questions.
         * @description Needs `jobs.manage` in the unit. The body is the job's whole set, 1 to 10 questions, replacing
         *     the stored one: a question or criterion without an `id` gets one. Each question, criterion,
         *     and follow-up passes the legal guardrail like a knockout question: a `block` finding refuses
         *     the write with `422`, code `compliance.<rule_id>` and the pointer of the text
         *     (`/questions/<i>/text`, `/questions/<i>/criteria/<j>/text`, or `/questions/<i>/follow_up`),
         *     and a `warn` finding is stored and listed under `compliance`. A `closed` or `filled` job
         *     answers `409 job-state-conflict`. Edits change future sessions only.
         */
        put: operations["putScreeningQuestions"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description List a job's pipeline stages in board order. Requires jobs.read. */
        get: operations["listPipelineStages"];
        put?: never;
        /** @description Create a pipeline stage. Requires jobs.manage. */
        post: operations["createPipelineStage"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /** @description Update a pipeline stage. Requires jobs.manage. */
        patch: operations["updatePipelineStage"];
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Archive an empty pipeline stage. Requires jobs.manage. */
        post: operations["archivePipelineStage"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getScorecardTemplate"];
        put: operations["putScorecardTemplate"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Submit a job for approval.
         * @description Needs `jobs.manage` in the unit. Moves a ready `draft` to `pending_approval` and records the
         *     submission: the headcount, the pay, the guardrail rule set version, and the `warn` rule IDs the
         *     approver sees. `422 job-not-ready` lists everything that is missing at once.
         */
        post: operations["submitJob"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/unpublish": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Unpublish an open job.
         * @description Needs `jobs.manage` in the unit. Moves an `open` job back to `draft`, which hides it from the
         *     public until it is approved again.
         */
        post: operations["unpublishJob"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/withdraw": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Withdraw a submission.
         * @description Needs `jobs.manage` in the unit. Moves a `pending_approval` job back to `draft` and marks the
         *     pending approval `withdrawn`. A JSON body selects the expected pending approval. If the
         *     request has no body, the current approval is withdrawn.
         */
        post: operations["withdrawJob"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/members": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List a business unit's members.
         * @description The active people who can act in the unit: owners and admins (`access: organization`) and
         *     users with a membership there (`access` is their role), by name. Needs `business_unit.read`
         *     in the unit. Every person field passes through the build's PII masker.
         */
        get: operations["listBusinessUnitMembers"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description The unit's offers, most recently updated first. Requires offers.read. */
        get: operations["listOffers"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers/{offer_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description One offer. Requires offers.read. */
        get: operations["getOffer"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /** @description Edit a draft offer. Requires offers.manage. */
        patch: operations["updateOffer"];
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/approve": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Approve a submitted revision. A pending approver who holds offers.approve. */
        post: operations["approveOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/recall": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Take a pending offer back to draft. Requires offers.manage. */
        post: operations["recallOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/reject": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Send a submitted offer back to draft. A pending approver who holds offers.approve. */
        post: operations["rejectOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/reopen": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Take an approved offer back to draft. Requires offers.manage. */
        post: operations["reopenOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/resend": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Issue a new link and email it; every older link stops. Requires offers.manage. */
        post: operations["resendOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/send": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Send an approved offer to the candidate. Requires offers.manage. */
        post: operations["sendOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/share": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Get a link to hand to the candidate; every older link stops. Requires offers.manage and a signed-in user: an API key is refused. */
        post: operations["shareOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/submit": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Submit a draft for approval. Requires offers.manage. */
        post: operations["submitOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/withdraw": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Withdraw a live offer. Requires offers.manage. */
        post: operations["withdrawOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/privacy-requests": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** List a business unit's privacy requests, overdue first. */
        get: operations["listUnitPrivacyRequests"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/privacy-requests/{id}/identity-check": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Record the identity check of a request filed in a phone session.
         * @description Requires `privacy.manage`. The request becomes `open` and completes as a recorded request
         *     does: staff hand the export to the person, or run the erasure. With `phone_checked` the phone
         *     is enrolled too; a `phone_revision` that is no longer current answers `409
         *     candidate.phone_changed`, and the request stays waiting.
         */
        post: operations["recordPrivacyRequestIdentityCheck"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Resolve an open review request and make the response available in the privacy portal. */
        post: operations["resolvePrivacyRequest"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/referral-links": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The caller's own links in the unit, newest first, with the applications each brought.
         * @description Requires a user session with `referrals.create`.
         */
        get: operations["listReferralLinks"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/scorecard-requests": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listScorecardRequests"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * One screening session with its questions and messages.
         * @description Needs `screening.read` in the unit.
         */
        get: operations["getScreeningSession"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/cancel": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Cancel an open screening session.
         * @description Needs `applications.manage` in the unit. Nothing pending is sent.
         */
        post: operations["cancelScreeningSession"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/confirm-recipient": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Confirm that a session's historical recipient was the candidate.
         * @description Needs `screening.manage` in the unit, which no API key holds. It releases the content that a
         *     contact correction hid, and gives no withdrawn consent back.
         */
        post: operations["confirmScreeningRecipient"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/talent-pool/lookup": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Finds the candidate of the talent pool who holds an identity key.
         * @description Needs a user session and `candidates.pii.read` in the unit. An exact lookup: a part of a key
         *     finds nothing. A key the caller sees masked finds nothing either. Lookups and searches share
         *     the limit of 60 per user per minute.
         */
        post: operations["lookupTalentByKey"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/talent-pool/natural-search": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Searches the talent pool of one business unit with a query in plain words.
         * @description Needs a user session and `candidates.pii.read` in the unit. The unit's LLM provider translates
         *     the words into the filter of the structured search; it receives no candidate data and no run
         *     of two or more digits. The server validates the answer, then runs the structured search, so
         *     every candidate returned gets an AI audit entry. At most 20 searches per user per minute.
         */
        post: operations["searchTalentPoolInPlainWords"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/talent-pool/search": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Searches the talent pool of one business unit.
         * @description Needs a user session and `candidates.pii.read` in the unit. Ranks the candidates who gave both
         *     the talent pool and the AI scoring consent. Every candidate returned gets an AI audit entry.
         *     At most 60 searches per user per minute.
         */
        post: operations["searchTalentPool"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/business-units/{business_unit_id}/unarchive": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Unarchive a business unit.
         * @description Needs `business_units.manage`. The unit's open jobs and career site come back online, and no
         *     job's status changes. Unarchiving an active unit changes nothing.
         */
        post: operations["unarchiveBusinessUnit"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/compliance-exports": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Export a compliance pack.
         * @description Needs `privacy.read` for `dpo` and `privacy.manage` for `eu_ai_act`. Only owner and admin
         *     users can export `eu_ai_act`. Returns a JSON document with the keys `pack`, `period`, `generated_at`,
         *     `notes`, and the sections of the pack. It holds no candidate PII: candidates appear by ID only.
         *
         *     - `dpo`: the privacy request register with deadline adherence, the consent ledger totals per
         *       purpose and notice version, the erasures and retention anonymizations, and the retention
         *       setting of every unit.
         *     - `eu_ai_act`: the AI audit log of the period with a verification of the whole chain and its
         *       head, the inventory of features, providers, and models, the share of AI evaluations with a
         *       human review request and their outcomes, and the AI notice versions shown. It runs a chain
         *       verification and counts toward the same limit as `POST /v1/ai-audit-logs/verify`: at most 5
         *       runs per organization per hour. The `input_digest` of an entry is comparison only.
         *
         *     The response has a fixed download deadline. A download interrupted by the deadline is
         *     incomplete. Retry the request to obtain a complete document.
         *
         *     Enterprise only: the Community build answers `403` with the `enterprise-feature` type.
         */
        post: operations["createComplianceExport"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/countries": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List countries.
         * @description Every officially assigned ISO 3166-1 alpha-2 code with its country pack, default currency
         *     and distance unit, and the kind of tax ID an organization has there. Needs no credential.
         */
        get: operations["listCountries"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/countries/{country_code}/job-profile": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Get a country's job profile.
         * @description The contract types of the country's pack, the languages a job may be written in, the pay
         *     transparency rule, and the legal guardrail's rule set version. Needs no credential.
         */
        get: operations["getCountryJobProfile"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/countries/{country_code}/privacy-profile": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Get a country's privacy profile.
         * @description The privacy rules of the country's pack: response deadlines per right, the retention rule,
         *     the legal hold, the talent pool validity, and the current notice versions with their hashes,
         *     without notice texts. Needs no credential.
         */
        get: operations["getCountryPrivacyProfile"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/edition": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Report the edition of the install without requiring credentials: `enterprise` when the build
         *     is Enterprise and at least one license is valid. It names no organization and no license.
         */
        get: operations["getEdition"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/files/{token}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Download a file through a signed URL.
         * @description Always an attachment with the canonical media type. Served by the local storage backend only.
         */
        get: operations["downloadFile"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/invitations": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List pending invitations.
         * @description Invitations that are neither accepted nor revoked, newest first, including expired ones.
         *     Needs `users.manage`, which an organization-wide `admin` API key holds.
         */
        get: operations["listInvitations"];
        put?: never;
        /**
         * Invite a person.
         * @description Sends an email with a link that is valid for 7 days. A pending invitation to the same address
         *     is replaced once the email is sent: nothing is stored before it, so a failed send leaves
         *     every invitation as it was. Needs `users.manage`, and `owners.manage` to invite an owner or to
         *     replace an owner's invitation. Every business unit is looked up in the caller's organization
         *     first: a unit of another organization is `404`. At most 100 business unit roles, one per unit.
         *
         *     Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
         */
        post: operations["createInvitation"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/invitations/accept": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Accept an invitation.
         * @description Creates the account with the invitation's role and memberships and signs it in: the response
         *     sets the `__Host-talvoro_session` cookie. Business units archived since the invitation was
         *     sent are left out. The request must carry `Origin` equal to the public origin.
         */
        post: operations["acceptInvitation"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/invitations/lookup": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Look up an invitation.
         * @description What an invitation link is for, before the person accepts it. The token travels in the body,
         *     never in a query string. Changes nothing. The request must carry `Origin` equal to the public
         *     origin.
         */
        post: operations["lookUpInvitation"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/invitations/{invitation_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /**
         * Revoke an invitation.
         * @description Its link stops working at once. Needs `users.manage`, and `owners.manage` for an owner
         *     invitation.
         *
         *     Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
         */
        delete: operations["revokeInvitation"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/invitations/{invitation_id}/resend": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Resend an invitation.
         * @description Sends a new link, valid for 7 days from now; the previous link stops working once the new one
         *     is stored, and keeps working if the send fails. Needs `users.manage`, and `owners.manage` for
         *     an owner invitation.
         *
         *     Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
         */
        post: operations["resendInvitation"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/license": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Read the license status.
         * @description The license of the caller's organization, the modules it allows now, and the seats used.
         *     Needs `license.read`. No license key is ever returned.
         */
        get: operations["getLicense"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/llm-credentials": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The LLM provider configuration.
         * @description The organization's bring-your-own-key provider, model, and whether a key is stored. Needs
         *     `llm_credentials.manage`.
         */
        get: operations["getLlmCredentials"];
        /**
         * Save the LLM provider configuration.
         * @description Replaces the whole configuration. `api_key` is encrypted for this organization before it is
         *     stored. A stored key is only ever sent to the endpoint it was saved for: omit `api_key` to
         *     keep the stored key only when `provider` and `base_url` both stay the same (`base_url` is
         *     compared after trimming spaces and a trailing slash; adding, removing, or changing it counts as
         *     a change). When either changes and `api_key` is omitted, a provider that needs a key fails with
         *     `422 validation-failed` (pointer `/api_key`, code `api_key.required`) and nothing is stored,
         *     and `ollama`, which needs no key, is saved with the stored key removed. Without
         *     `SECRETS_ENCRYPTION_KEYS` on the server, a request with a key fails with
         *     `503 encryption-not-configured` and stores nothing. With `expected_version`, a save over
         *     another state fails with `409 llm-credentials-changed` and stores nothing, unless the request
         *     has no `api_key` and every member equals the stored one. Needs `llm_credentials.manage`.
         */
        put: operations["putLlmCredentials"];
        post?: never;
        /**
         * Remove the LLM provider configuration.
         * @description Deletes the configuration and its key; the organization's next LLM call fails as not
         *     configured. Idempotent. Needs `llm_credentials.manage`.
         */
        delete: operations["deleteLlmCredentials"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/mcp-keys": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List the organization's MCP keys.
         * @description Needs `api_keys.manage`.
         */
        get: operations["listMcpKeys"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/mcp-keys/{mcp_key_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /**
         * Revoke any MCP key of the organization.
         * @description Idempotent. Needs `api_keys.manage`.
         */
        delete: operations["revokeMcpKey"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/me": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The signed-in user.
         * @description The user, their organization, the business units they can read, their permissions, and the
         *     organization's effective edition.
         */
        get: operations["getMe"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/me/gate-proposals": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List your gate decision proposals.
         * @description Needs a signed-in person. Proposals are deleted 30 days after they stop being pending.
         */
        get: operations["listMyGateProposals"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/me/gate-proposals/{proposal_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /**
         * Cancel a gate decision proposal.
         * @description Needs the proposing person's own session. A proposal that is no longer pending stays as it is.
         */
        delete: operations["cancelGateProposal"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/me/gate-proposals/{proposal_id}/confirm": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Confirm a gate decision proposal.
         * @description Needs the proposing person's own session and, in the job's unit, `jobs.approve` now. Makes the
         *     proposed decision as that person, once, if the submission it was made for is still pending and
         *     the key that proposed it is still live.
         */
        post: operations["confirmGateProposal"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/me/mcp-keys": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List your MCP keys.
         * @description Needs `mcp_keys.manage_own`.
         */
        get: operations["listMyMcpKeys"];
        put?: never;
        /**
         * Create an MCP key.
         * @description The key acts as the signed-in user, on `/mcp` only, until it expires or is revoked. Returns
         *     the full key in this response only. Needs `mcp_keys.manage_own` and the current password; a
         *     wrong one counts toward the sign-in limits. The user is told by email.
         */
        post: operations["createMcpKey"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/me/mcp-keys/{mcp_key_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /**
         * Revoke one of your MCP keys.
         * @description Idempotent. Needs `mcp_keys.manage_own`.
         */
        delete: operations["revokeMyMcpKey"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/me/offer-approvals": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Offers waiting for the signed-in user's decision, in units where they hold offers.approve now. */
        get: operations["listMyOfferApprovals"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/me/password": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Change the password.
         * @description Needs the current password; a wrong one counts toward the sign-in limits of the user's
         *     organization and email, and of the client address. Every other session of the user ends;
         *     this one stays.
         */
        post: operations["changePassword"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/messaging/accounts": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List the messaging accounts.
         * @description Every account of the organization, oldest first, disabled ones included. Never a secret.
         *     Needs `messaging.manage`.
         */
        get: operations["listMessagingAccounts"];
        put?: never;
        /**
         * Create a messaging account.
         * @description At most one `active` account per kind. The secrets are encrypted for this organization before
         *     they are stored and never come back. A WhatsApp account's response carries `verify_token`,
         *     shown once. A provider account (the business account ID or the account SID) can belong to one
         *     organization only. Without `SECRETS_ENCRYPTION_KEYS` on the server the request fails with
         *     `503 encryption-not-configured`. A missing or mismatched `SCREENING_HASH_KEY` also refuses
         *     secret writes with `503 service-unavailable`. Needs `messaging.manage`.
         */
        post: operations["createMessagingAccount"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/messaging/accounts/{account_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Change a messaging account.
         * @description Any field of the creation except `kind`. A secret that is omitted keeps the stored one. When
         *     the change touches `templates`, `provider_account_id`, `sender_id`, or `access_secret`, the
         *     provider checks the account as it will be (stored values with the change applied) before
         *     anything is stored. An account that changed while the request ran answers `409 conflict`: read
         *     it again and retry. A disabled account cannot be changed. Needs `messaging.manage`.
         */
        patch: operations["updateMessagingAccount"];
        trace?: never;
    };
    "/v1/messaging/accounts/{account_id}/disable": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Disable a messaging account.
         * @description A disabled account sends nothing and its webhooks get `401`. Disabling is final and
         *     idempotent: there is no way back and no `DELETE`, because the account's ID stays in its
         *     sessions. Needs `messaging.manage`.
         */
        post: operations["disableMessagingAccount"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/offers/current": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description The offer of the link's token. Public. A phone-bound offer also needs the proof grant. */
        get: operations["getCurrentOffer"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/offers/current/accept": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Accepts the offer of the link's token. Public. Requires Origin. An identical retry of an accepted offer answers 200. */
        post: operations["acceptCurrentOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/offers/current/decline": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Declines the offer of the link's token. Public. Requires Origin. */
        post: operations["declineCurrentOffer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/offers/current/proof": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Candidate offer page contract preview. Public, with the entry token of a phone-bound offer. It answers 200 only for an entry credential of the current link version, with phone delivery, a current contact binding and a candidate who is not anonymized; a plain offer link token is refused. Sent, expired, withdrawn and answered offers, a lapsed phone enrollment and a number that is now shared all answer the same 200, byte for byte, so the response does not tell them apart. */
        get: operations["getOfferProofPrompt"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/offers/current/proof/request": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Candidate offer page contract preview. Public, with the entry token of a phone-bound offer. Requires Origin. The answer is the same whether or not a code was sent. */
        post: operations["requestOfferProof"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/offers/current/proof/verify": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Candidate offer page contract preview. Public, with the entry token of a phone-bound offer. Requires Origin. */
        post: operations["verifyOfferProof"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/organization": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The organization.
         * @description The caller's organization. Every signed-in user holds `organization.read`.
         */
        get: operations["getOrganization"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Rename the organization.
         * @description Needs `organization.manage`. The slug cannot change.
         */
        patch: operations["updateOrganization"];
        trace?: never;
    };
    "/v1/portal/ai-evaluations": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List the signed-in candidate's AI evaluations, newest first.
         * @description Needs a portal session opened by an email link: a phone session reads no evaluation.
         */
        get: operations["listPortalAiEvaluations"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/application-confirmations": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Open the session of an application's confirmation link. It confirms nothing. */
        post: operations["redeemApplicationConfirmation"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/application-submissions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List the applications waiting for confirmation under the proven email.
         * @description Requires a confirmation session, or a portal session opened by an email link.
         */
        get: operations["listApplicationSubmissions"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/application-submissions/{submission_id}/confirmation": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Confirm one application with the email it was made under.
         * @description Requires a confirmation session, or a portal session opened by an email link. Idempotent.
         */
        post: operations["confirmApplicationSubmission"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/applications": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The signed-in candidate's applications, newest first.
         * @description A phone session never gets an evaluation, and an unenrolled one gets no application. An
         *     evaluation is the explanation of the fit in plain language, without a score or a rank.
         */
        get: operations["listPortalApplications"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/capabilities": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Which public portal flags an organization has. An unknown slug answers both `false`.
         * @description Both flags are `true` exactly when the organization has a code channel. They read no counter,
         *     so a spent allowance never changes them and they cannot tell anyone whether a number is held.
         */
        get: operations["getPortalCapabilities"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/codes": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Request a one-time sign-in code for a phone number.
         * @description Always the same `202` with a `challenge_token` of the same shape: for an unknown organization,
         *     a number nobody holds, a number held in several units, and a request over a limit. The code is
         *     sent after the response, once, to a number that a candidate of the organization holds. The
         *     request must carry `Origin` equal to the public origin.
         */
        post: operations["requestPortalCode"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/codes/recover": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Check a recovery code.
         * @description The handle comes from the link of the recovery message (its fragment, never a query) and the
         *     code from the same message. A correct pair opens a portal session on the one candidate the user
         *     sent it for and sets the `__Host-talvoro_portal` cookie; the number is never matched to other
         *     units. Every failure is the same `422 code.invalid`, including an unknown handle, which charges
         *     nothing.
         */
        post: operations["recoverPortalCode"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/codes/select": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Redeem the selection token of one unit. */
        post: operations["selectPortalCodeUnit"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/codes/verify": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Check a sign-in code.
         * @description A correct code for a number that one candidate holds opens a portal session and sets the
         *     `__Host-talvoro_portal` cookie. For a number held in several units it opens none and lists the
         *     units, each with a selection token. Every failure is the same `422 code.invalid`: a wrong,
         *     expired, used, exhausted, revoked, throttled or unknown code, and one that was never sent.
         */
        post: operations["verifyPortalCode"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/consents/receipts/{consent_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * A consent receipt.
         * @description One ledger row of the signed-in candidate, with the notice it records.
         */
        get: operations["getPortalConsentReceipt"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/consents/{purpose}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        /**
         * Grant or withdraw consent.
         * @description `grant` records the purpose's notice the candidate saw, which must be the current one
         *     (`409 notice-changed` otherwise); a `talent_pool` grant expires after the pack's talent pool
         *     validity. Granting a purpose that is already active under the same notice changes nothing and
         *     returns the existing receipt. `withdraw` takes effect at once; withdrawing a purpose that is
         *     not active changes nothing. While the candidate's erasure is scheduled behind a legal hold, a
         *     grant is refused (`409 erasure-scheduled`) and a withdrawal still works. Only the candidate
         *     can do this: no staff route writes consent. The request must carry `Origin` equal to the
         *     public origin.
         */
        put: operations["putPortalConsent"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/erasure": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Erase the signed-in candidate's personal data.
         * @description Needs a portal session opened in the last 15 minutes (`403 recent-sign-in-required`
         *     otherwise) and `Origin` equal to the public origin. Without a legal hold, the candidate's
         *     personal data is erased at once and the receipt says `completed`; the portal session ends with
         *     it. Under a legal hold (the US one-year record hold), every consent is withdrawn at once and
         *     the erasure is `scheduled` for the end of the hold. Erasing again returns the same receipt.
         */
        post: operations["erasePortalCandidate"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/export": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Download the signed-in candidate's own data as JSON.
         * @description The document is streamed: when the session ends or the candidate is erased on the way, the
         *     body stops unclosed and is not valid JSON. A repeat in the same session is the same request.
         */
        get: operations["downloadPortalExport"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/links": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Request a privacy portal link.
         * @description For each candidate with this email in the organization who is not anonymized, in every
         *     business unit, a single-use link to `/privacy/{organization_slug}/open` that works for 24
         *     hours is emailed in the candidate's locale. At most 3 emails per organization and email per
         *     hour. The response is the same `202` with the same empty body in every case: an unknown
         *     organization or email, an anonymized candidate, several candidates, and an address over its
         *     limit. The request must carry `Origin` equal to the public origin.
         */
        post: operations["requestPortalLink"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/me": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The signed-in candidate's privacy overview.
         * @description Their record, the controller, the effective privacy profile's deadlines and dates, every
         *     notice in their locale, and the state of each consent.
         */
        get: operations["getPortalMe"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/requests": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Open a request for human review or to dispute candidate data.
         * @description The `Idempotency-Key` header (a UUID, new for each submission) makes a retry safe: a request
         *     is stored once per key, with one audit entry, however many times it is sent.
         */
        post: operations["createPortalPrivacyRequest"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/requests/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** Read one of the signed-in candidate's own privacy requests. */
        get: operations["getPortalPrivacyRequest"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/requests/{id}/confirm": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Confirm a request that was filed in a phone session.
         * @description Needs a portal session opened by an email link of the same candidate. An export downloads in
         *     this session as `GET /v1/portal/export` does, and this session may repeat it for 24 hours after it
         *     completed; an erasure runs under the 15-minute rule of
         *     `POST /v1/portal/erasure` and answers its receipt. Writes `privacy_request.identity_checked`
         *     with `identity_confirmed_via: email_link`.
         */
        post: operations["confirmPortalPrivacyRequest"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/sessions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Open a privacy portal session with a link.
         * @description The link works once. On success the response sets the `__Host-talvoro_portal` cookie
         *     (`HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`, no `Domain`). The session belongs to the
         *     link's candidate, lasts at most 2 hours, and ends after 30 minutes without activity. The
         *     request must carry `Origin` equal to the public origin.
         */
        post: operations["createPortalSession"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/portal/sessions/current": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /**
         * Sign out of the privacy portal and of the application confirmation page.
         * @description Ends every applicant session the request's cookies name, the portal's and the confirmation's,
         *     and clears both cookies. Without a valid session it still returns `204`; a staff session is
         *     never touched. The request must carry `Origin` equal to the public origin.
         */
        delete: operations["deleteCurrentPortalSession"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/privacy-requests": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** Read the organization's privacy request register, overdue first. */
        get: operations["listPrivacyRequests"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/privacy/application-submission-erasures": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Delete the unconfirmed submissions a person sent under an email, in every unit.
         * @description Phone submissions are not selected: a number can be shared, so they expire on their own.
         */
        post: operations["eraseApplicationSubmissions"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/privacy/code-channel": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The code channel's status and the four lanes of the day.
         * @description Requires `privacy.read`. The counters are the reservations of the delivery claim; the
         *     allowances split the daily ceiling (a recovery reserve of 10% at least 10, a quarter each for
         *     confirmations and notices, the rest for public sign-in) plus today's raise.
         */
        get: operations["getCodeChannel"];
        /**
         * Change the daily code send ceiling.
         * @description Requires `privacy.manage`. From 40 to 10,000; it takes effect from the next UTC day (today's
         *     raise is kept). Writes `code_channel.ceiling_changed` with the user and both values.
         */
        put: operations["putCodeChannelCeiling"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/privacy/code-channel/today": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        /**
         * Raise today's code send ceiling.
         * @description Requires `privacy.manage`. Above today's ceiling and at most 10,000; the difference adds to
         *     the recovery lane only and never to the public allowance. The next UTC day starts from
         *     `daily_ceiling` again. Writes `code_channel.ceiling_raised_today` with the user and both
         *     values.
         */
        put: operations["raiseCodeChannelToday"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/privacy/confirmation-emails": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Today's confirmation emails against the organization's daily ceiling.
         * @description Requires `privacy.read`.
         */
        get: operations["getConfirmationEmails"];
        /**
         * Change the daily confirmation email ceiling, from 100 to 100,000.
         * @description Requires `privacy.manage`.
         */
        put: operations["updateConfirmationEmails"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/public/organizations/{organization_slug}/application-codes": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Send a new code for a phone submission.
         * @description Public: no credential. The answer has the same form whether or not a code is sent.
         */
        post: operations["requestApplicationCode"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/public/organizations/{organization_slug}/career-sites": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * An organization's published career sites.
         * @description Public: no credential. An unknown organization and one without a published site get the same
         *     `404`.
         */
        get: operations["listPublicCareerSites"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * A published career site. Drafts and prompt history are never served.
         * @description Public: no credential. Every way of finding nothing is the same `404`.
         */
        get: operations["getPublicCareerSite"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/public/organizations/{organization_slug}/feeds/jobs.xml": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The XML feed of an organization's open jobs, for job boards.
         * @description Public: no credential. Newest first, at most 5,000 jobs. An unknown organization and an
         *     organization with no open job get the same `404` as every public read.
         */
        get: operations["getJobFeed"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/public/organizations/{organization_slug}/jobs": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * An organization's open jobs.
         * @description Public: no credential. Only `open` jobs exist here. An unknown organization, an organization
         *     with no open job, and anything else without a job to show all get the same `404`.
         */
        get: operations["listPublicJobs"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/public/organizations/{organization_slug}/jobs/{job_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * An open job.
         * @description Public: no credential. A job in any status but `open`, another organization's job, an unknown
         *     job, and an unknown organization all get the same `404`.
         */
        get: operations["getPublicJob"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/public/organizations/{organization_slug}/jobs/{job_id}/application-form": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The application form of an open job.
         * @description Public: no credential. A job in any status but `open`, another organization's job, an unknown
         *     job, and an unknown organization all get the same `404`.
         */
        get: operations["getApplicationForm"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Apply for an open job.
         * @description Public: no credential. The request must carry `Origin` equal to the public origin. Every
         *     `202` has the same form, whatever exists.
         */
        post: operations["submitApplication"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/roles": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * The role matrix.
         * @description The built-in organization roles, business unit roles, and the permissions each holds.
         *     Read-only: roles cannot be edited. `client_reviewer` is listed in both editions and marked
         *     `enterprise`. Needs `roles.read`.
         */
        get: operations["getRoleMatrix"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/scheduling/current": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Candidate booking page contract preview. Public: the link token is the only credential. */
        get: operations["getSchedulingState"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/scheduling/current/book": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Candidate booking page contract preview. Public. Requires Origin. */
        post: operations["bookSchedulingSlot"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/scheduling/current/calendar.ics": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Candidate booking page contract preview. Public. The interview as an RFC 5545 file, without the link or its token. */
        get: operations["getSchedulingCalendarFile"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/scheduling/current/cancel": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Candidate booking page contract preview. Public. Requires Origin. A cancel ends the link, so a retry answers 401. */
        post: operations["cancelSchedulingBooking"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/scheduling/current/reschedule": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Candidate booking page contract preview. Public. Requires Origin. A retry with the same booking_id answers the current state. */
        post: operations["rescheduleSchedulingBooking"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/scheduling/current/slots": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Candidate booking page contract preview. Public. A slot is in the window when from <= starts_at < to. The window is at most 336 elapsed hours (not 14 calendar days). The server cuts the window to the minimum notice and the horizon instead of refusing it, and a window with nothing left answers 200 with an empty list. At most 30 reads per link per minute. */
        get: operations["listSchedulingSlots"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/screening/current": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description What the screening link of a message shows: the privacy notices, the recorded choice, and whether the screening is open. Public and read only. A link stays readable after its screening has ended. */
        get: operations["getCurrentScreening"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/sso/oidc": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** Read the organization's OIDC configuration. Requires the Enterprise edition and an owner. */
        get: operations["getSsoConfiguration"];
        /**
         * Save the organization's OIDC configuration. A new issuer or client ID requires a client
         *     secret, even when a secret is already stored for the previous provider identity. With
         *     `expected_version`, a save over another state fails with `409 sso-configuration-changed` and
         *     stores nothing, unless the request has no `client_secret` and every member equals the stored
         *     one.
         */
        put: operations["putSsoConfiguration"];
        post?: never;
        /** Remove the organization's OIDC configuration. Requires the Enterprise edition and an owner. */
        delete: operations["deleteSsoConfiguration"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/users": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List users.
         * @description The users of the caller's organization by name, with their organization role, status, and
         *     the memberships the caller can see. Needs `users.read`.
         */
        get: operations["listUsers"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/users/{user_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Change a user.
         * @description The display name and the organization role. Needs `users.manage`, and `owners.manage` when
         *     the user is or becomes an owner. Promoting a member to `admin` or `owner` removes their
         *     memberships; demoting to `member` leaves them with none until they are set. With
         *     `expected_access_version`, a user whose access changed since that read is left as it is.
         *
         *     Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
         */
        patch: operations["updateUser"];
        trace?: never;
    };
    "/v1/users/{user_id}/deactivate": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Deactivate a user.
         * @description The user can no longer sign in, and every session of theirs ends before the response is
         *     sent. Needs `users.manage`, and `owners.manage` for an owner. Nobody deactivates themselves,
         *     and the last active owner stays.
         *
         *     Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
         */
        post: operations["deactivateUser"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/users/{user_id}/memberships": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        /**
         * Replace a user's memberships.
         * @description The body is the complete new set: one role per business unit. Only `member` users have
         *     memberships. Needs `users.manage`. Every business unit is looked up in the caller's
         *     organization first: a unit of another organization is `404`. At most 100 entries, one per unit.
         *     With `expected_access_version`, a set chosen from an out-of-date read is refused.
         *
         *     Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
         */
        put: operations["replaceUserMemberships"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/users/{user_id}/reactivate": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Reactivate a user.
         * @description The user can sign in again with their password. Needs `users.manage`, and `owners.manage`
         *     for an owner.
         *
         *     Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
         */
        post: operations["reactivateUser"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/webhook-endpoints": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** List the webhook endpoints. */
        get: operations["listWebhookEndpoints"];
        put?: never;
        /** Create a webhook endpoint. */
        post: operations["createWebhookEndpoint"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/webhook-endpoints/{endpoint_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** Read a webhook endpoint. */
        get: operations["getWebhookEndpoint"];
        put?: never;
        post?: never;
        /** Delete a webhook endpoint. */
        delete: operations["deleteWebhookEndpoint"];
        options?: never;
        head?: never;
        /**
         * Change a webhook endpoint.
         * @description Disabling cancels the pending deliveries; enabling again does not resume them.
         */
        patch: operations["updateWebhookEndpoint"];
        trace?: never;
    };
    "/v1/webhook-endpoints/{endpoint_id}/deliveries": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** The delivery log of an endpoint. */
        get: operations["listWebhookDeliveries"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/webhook-endpoints/{endpoint_id}/deliveries/{delivery_id}/redeliver": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Send one delivery again. */
        post: operations["redeliverWebhook"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/webhook-endpoints/{endpoint_id}/rotate-secret": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Replace a webhook signing secret. */
        post: operations["rotateWebhookSecret"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/webhook-endpoints/{endpoint_id}/test": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Send a test event. */
        post: operations["testWebhookEndpoint"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/webhooks/messaging/whatsapp_cloud/{account_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** Answer Meta's subscription handshake. */
        get: operations["verifyWhatsappWebhook"];
        put?: never;
        /** Receive WhatsApp messages and delivery receipts. */
        post: operations["receiveWhatsappWebhook"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
}
export type webhooks = Record<string, never>;
export interface components {
    schemas: {
        /** @description Accepting an invitation. */
        AcceptInvitation: {
            /** @description 1 to 120 characters after trimming. */
            display_name: string;
            /** @description 12 to 128 characters, not trimmed, not the email address. */
            password: string;
            /** @description From the link's fragment. */
            token: string;
        };
        AcceptOfferRequest: {
            /** @description Must be `true`. */
            agree_to_electronic_signature: boolean;
            disclosure_sha256: string;
            /** Format: int32 */
            disclosure_version: number;
            letter_sha256: string;
            signature_name: string;
        };
        /** @description The outcome of a chain verification. */
        AiAuditChainVerification: {
            broken_reason?: null | components["schemas"]["BrokenReasonBody"];
            /**
             * Format: int64
             * @description Every entry of the organization's chain.
             */
            entries: number;
            /**
             * Format: int64
             * @description Entries whose evaluation was erased with an anonymized candidate. They still verify.
             */
            erased_entries: number;
            /**
             * Format: uuid
             * @description The first entry that does not check out. Absent when verified, and for `head_mismatch`.
             */
            first_broken_entry_id?: string | null;
            head: components["schemas"]["ChainHeadBody"];
            /** @description `true` when every entry and the head check out. */
            verified: boolean;
        };
        AiAuditLog: {
            entries: components["schemas"]["ComplianceAiAuditEntry"][];
            entries_total: number;
        };
        /**
         * @description One entry of the AI audit log. It holds no personal data: the evaluation itself is kept apart
         *     and erased with the candidate.
         */
        AiAuditLogEntry: {
            /** Format: uuid */
            business_unit_id: string;
            /** Format: uuid */
            candidate_id: string;
            /**
             * Format: int64
             * @description The entry's position in the organization's chain, from 1.
             */
            chain_seq: number;
            /**
             * Format: int32
             * @description The canonical encoding version (`1` = `talvoro.ai-audit.v1`, `2` = `talvoro.ai-audit.v2`).
             */
            chain_version: number;
            /**
             * Format: uuid
             * @description The granted consent ledger row that authorized the operation.
             */
            consent_id: string;
            /** @description The feature's stable name, such as `resume.score`. */
            feature: string;
            /** Format: uuid */
            id: string;
            /**
             * @description Input digest (comparison only): HMAC-SHA-256 of the canonical inputs under the entry's salt, 64 lowercase hex digits.
             *     It is not proof of what was sent, and chain verification never checks it.
             *     comparison only: the inputs are not stored, so this cannot be recomputed from Veytor's data.
             *     While the salt exists, a copy of the claimed inputs can be compared with it; after erasure, nothing can.
             */
            input_digest: string;
            /** @description The LLM gateway purpose of the call. */
            llm_purpose: string;
            model: string;
            /** Format: date-time */
            occurred_at: string;
            /** @description HMAC-SHA-256 of the evaluation under the entry's salt, 64 lowercase hex digits. */
            payload_digest: string;
            /** @description `true` once the evaluation was erased with the candidate. The entry still verifies. */
            payload_erased: boolean;
            /** @description The previous entry's `row_hash` (32 zero bytes for the first), 64 lowercase hex digits. */
            prev_hash: string;
            /** @description The version of the trusted instructions. */
            prompt_version: string;
            provider: string;
            /** @description `ai_scoring` or `interview_recording`. */
            purpose: string;
            /** @description The request ID of the request or job that made the call, when Veytor generated it. */
            request_id?: string | null;
            /** @description SHA-256 of `prev_hash` and the entry's canonical encoding, 64 lowercase hex digits. */
            row_hash: string;
            /**
             * Format: uuid
             * @description The LLM gateway usage record of the call. Null on a score computed from stored embeddings
             *     and on a `talent.search` entry.
             */
            usage_record_id: string | null;
            weights: components["schemas"]["WeightsBody"];
        };
        /** @description A page of the AI audit log. */
        AiAuditLogList: {
            /** @description Newest first. */
            items: components["schemas"]["AiAuditLogEntry"][];
            /** @description Pass it as `cursor` for the next page; `null` on the last page. */
            next_cursor?: string | null;
        };
        AnalyticsDashboard: {
            /**
             * Format: date-time
             * @description The database time of the snapshot every widget was read from.
             */
            as_of: string;
            business_unit_ids: string[];
            dashboard: string;
            period: components["schemas"]["AnalyticsPeriod"];
            widgets: components["schemas"]["Widget"][];
        };
        AnalyticsDrilldown: {
            items: components["schemas"]["DrilldownApplication"][];
            next_cursor?: string | null;
            /**
             * Format: int64
             * @description The number on the bar or cell for the same filters.
             */
            total: number;
        };
        AnalyticsPeriod: {
            /** Format: date */
            from: string;
            /** Format: date */
            to: string;
        };
        /** @description An API key, without the key itself. */
        ApiKeyBody: {
            /** Format: date-time */
            created_at: string;
            /**
             * Format: uuid
             * @description The user who created the key. The key keeps working when that user is deactivated.
             */
            created_by: string;
            /** @description `tlv_<key_id>`: identifies the key and cannot authenticate. */
            display_prefix: string;
            /**
             * Format: date-time
             * @description `null` for a key that does not expire.
             */
            expires_at?: string | null;
            grant: components["schemas"]["ApiKeyGrantBody"];
            /** Format: uuid */
            id: string;
            /** @description The unit's inbound relay key: it can post mailed-in messages and nothing else. */
            inbound_email_relay: boolean;
            /**
             * Format: date-time
             * @description Recorded at most once per minute; `null` until the key is first used.
             */
            last_used_at?: string | null;
            name: string;
            /**
             * Format: date-time
             * @description `null` until the key is revoked.
             */
            revoked_at?: string | null;
        };
        /** @description The grant recorded for an API key. */
        ApiKeyGrantBody: {
            /**
             * Format: uuid
             * @description The unit of a business unit role; absent or `null` for `admin`.
             */
            business_unit_id?: string | null;
            role: components["schemas"]["ApiKeyRoleName"];
        };
        /** @description The organization's API keys. */
        ApiKeyList: {
            /** @description Newest first, revoked and expired keys included. */
            api_keys: components["schemas"]["ApiKeyBody"][];
        };
        /**
         * @description The role recorded for an API key.
         * @enum {string}
         */
        ApiKeyRoleName: "admin" | "recruiter" | "hiring_manager" | "interviewer" | "client_reviewer";
        ApplicationCodeChallenge: {
            challenge_token: string;
        };
        ApplicationCodeRequest: {
            confirmation_token: string;
        };
        ApplicationConfirmation: {
            /** Format: date-time */
            confirmed_at: string;
            consent: components["schemas"]["ApplicationConsentOutcome"];
            granted: components["schemas"]["ApplicationConsentPurpose"][];
        };
        ApplicationConfirmationToken: {
            token: string;
        };
        /** @enum {string} */
        ApplicationConfirmedVia: "email_link" | "phone_code";
        ApplicationConsentChoice: {
            notice_sha256: string;
            /** Format: int32 */
            notice_version: number;
            purpose: components["schemas"]["ApplicationConsentPurpose"];
        };
        /** @enum {string} */
        ApplicationConsentOutcome: "granted" | "none_ticked" | "not_recorded" | "portal_only";
        /**
         * @description The purposes the form offers.
         * @enum {string}
         */
        ApplicationConsentPurpose: "ai_scoring" | "talent_pool";
        ApplicationController: {
            display_name: string;
            privacy_contact_email: string | null;
        };
        ApplicationDuplicateHint: {
            /** Format: uuid */
            candidate_id: string;
            keys: components["schemas"]["DuplicateHintKey"][];
        };
        /** @enum {string} */
        ApplicationFileType: "pdf" | "docx" | "jpeg" | "png";
        ApplicationFiles: {
            accepted: components["schemas"]["ApplicationFileType"][];
            /** Format: int64 */
            max_bytes: number;
        };
        ApplicationForm: {
            files: components["schemas"]["ApplicationFiles"];
            form_revision: string;
            job: components["schemas"]["ApplicationFormJob"];
            knockout_questions: components["schemas"]["ApplicationFormQuestion"][];
            privacy: components["schemas"]["ApplicationPrivacy"];
            tax_id: null | components["schemas"]["ApplicationTaxIdField"];
        };
        ApplicationFormJob: {
            /** Format: uuid */
            id: string;
            language: components["schemas"]["JobLanguageName"];
            title: string;
        };
        /** @description A knockout question, never its disqualifying answer. */
        ApplicationFormQuestion: {
            /** Format: uuid */
            id: string;
            question: string;
        };
        /** @enum {string} */
        ApplicationIdentityField: "full_name" | "email" | "phone" | "linkedin_url" | "tax_id";
        /** @description The `application` part. The contact key is the email when given, else the phone. */
        ApplicationInput: {
            consents: components["schemas"]["ApplicationConsentChoice"][];
            email?: string | null;
            form_revision: string;
            full_name: string;
            knockout_answers: components["schemas"]["ApplicationKnockoutAnswer"][];
            linkedin_url?: string | null;
            locale: components["schemas"]["JobLanguageName"];
            phone?: string | null;
            phone_country_code?: string | null;
            privacy_notice: components["schemas"]["ApplicationNoticeShown"];
            referral_code?: string | null;
            tax_id?: string | null;
            utm_source?: string | null;
            /** @description The honeypot the form hides. A person leaves it empty. */
            website: string;
        };
        ApplicationIntake: {
            knockout_flagged: boolean;
            referral: null | components["schemas"]["ApplicationReferral"];
            source: components["schemas"]["ApplicationSource"];
            source_detail: string | null;
            /** @description Oldest first. */
            submissions: components["schemas"]["ApplicationIntakeSubmission"][];
        };
        ApplicationIntakeSubmission: {
            /** Format: date-time */
            confirmed_at: string;
            confirmed_via: components["schemas"]["ApplicationConfirmedVia"];
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            document_id: string;
            duplicate_hints: components["schemas"]["ApplicationDuplicateHint"][];
            form_revision: string;
            /** Format: uuid */
            id: string;
            identity_mismatch: components["schemas"]["ApplicationIdentityField"][];
            kind: components["schemas"]["ApplicationSubmissionKind"];
            knockout: components["schemas"]["IntakeKnockout"];
            privacy_notice: components["schemas"]["IntakePrivacyNotice"];
            submitted_contact: components["schemas"]["IntakeSubmittedContact"];
        };
        ApplicationKnockoutAnswer: {
            answer: components["schemas"]["KnockoutAnswerValue"];
            /** Format: uuid */
            question_id: string;
        };
        ApplicationNoticeShown: {
            sha256: string;
            /** Format: int32 */
            version: number;
        };
        ApplicationPrivacy: {
            controller: components["schemas"]["ApplicationController"];
            privacy_notice: components["schemas"]["ApplicationPrivacyNotice"];
            purposes: components["schemas"]["ApplicationPurpose"][];
        };
        ApplicationPrivacyNotice: {
            pack: string;
            sha256: string;
            text: string;
            /** Format: int32 */
            version: number;
        };
        ApplicationPurpose: {
            notice: components["schemas"]["ApplicationPurposeNotice"];
            purpose: components["schemas"]["ApplicationConsentPurpose"];
        };
        ApplicationPurposeNotice: {
            sha256: string;
            text: string;
            /** Format: int32 */
            version: number;
        };
        ApplicationReceipt: {
            /** @description Null exactly when the request named an email. */
            challenge_token: string | null;
            /** @description Null exactly when the request named an email. */
            confirmation_token: string | null;
            reference: string;
        };
        ApplicationReferral: {
            referrer: components["schemas"]["ApplicationReferrer"];
        };
        ApplicationReferrer: {
            display_name: string;
            /** Format: uuid */
            id: string;
        };
        ApplicationScorecards: {
            /** Format: uuid */
            application_id: string;
            candidate: components["schemas"]["ScorecardCandidate"];
            job: components["schemas"]["ScorecardJob"];
            stages: components["schemas"]["StageScorecards"][];
        };
        /** @enum {string} */
        ApplicationSource: "staff" | "talent_rediscovery" | "career_site" | "job_board" | "referral" | "email";
        /** @enum {string} */
        ApplicationSubmissionKind: "initial" | "resubmission";
        ApplicationTaxIdField: {
            kind: components["schemas"]["ApplicationTaxIdKind"];
            label: string;
        };
        /**
         * @description Offered only where the job's Country Pack marks it customary at application.
         * @enum {string}
         */
        ApplicationTaxIdKind: "cpf";
        ApplicationUpload: {
            application: components["schemas"]["ApplicationInput"];
            /**
             * Format: binary
             * @description PDF, DOCX, JPEG, or PNG by magic bytes, at most 10 MiB.
             */
            resume: string;
        };
        /** @description One submission of a job for approval, and how it ended. */
        ApprovalBody: {
            /** @description The approver's reason; required to reject. */
            comment?: string | null;
            /** Format: date-time */
            decided_at?: string | null;
            decided_by?: null | components["schemas"]["CreatedByBody"];
            /**
             * @description The name of the user or API key that decided, masked as `submitted_by_name` is; `null`
             *     while the approval is pending, and when it is masked or not found.
             */
            decided_by_name: string | null;
            decision?: null | components["schemas"]["ApprovalDecisionName"];
            /**
             * Format: int32
             * @description The openings that were not cancelled at submission.
             */
            headcount: number;
            /** Format: uuid */
            id: string;
            /** @description The guardrail rule set version at submission. */
            rules_version: string;
            salary?: null | components["schemas"]["ApprovalSalaryBody"];
            /** @description An organization owner approved their own submission. */
            self_approved: boolean;
            /** Format: date-time */
            submitted_at: string;
            submitted_by: components["schemas"]["CreatedByBody"];
            /**
             * @description The name of the user or API key that submitted. A user's name passes the unit's PII
             *     masking; `null` when it is masked or not found.
             */
            submitted_by_name: string | null;
            /** @description The `warn` findings the approver saw. */
            warning_rule_ids: string[];
        };
        /**
         * @description How a submission ended: `approved`, `rejected`, or `withdrawn`.
         * @enum {string}
         */
        ApprovalDecisionName: "approved" | "rejected" | "withdrawn";
        /** @description A job's approvals. */
        ApprovalList: {
            /** @description Newest first. */
            items: components["schemas"]["ApprovalBody"][];
        };
        /** @description The pay that was submitted for approval. */
        ApprovalSalaryBody: {
            /** @description ISO 4217, such as `BRL`. */
            currency: string;
            /** Format: int64 */
            max_cents: number;
            /** Format: int64 */
            min_cents: number;
            period: components["schemas"]["SalaryPeriodName"];
        };
        /** @description The decision on a pending submission. */
        ApproveRequest: {
            /**
             * Format: uuid
             * @description The pending approval, as `pending_approval.id` of the job names it.
             */
            approval_id: string;
            /** @description The approver's reason, at most 1,000 characters. */
            comment?: string | null;
        };
        /** @description The answer of the AI Job Architect operation (spec §7.7). */
        ArchitectBody: {
            /** @description The legal guardrail's findings on the proposal, as if it were the job's content. */
            compliance: components["schemas"]["ComplianceBody"];
            generation: components["schemas"]["GenerationBody"];
            proposal: components["schemas"]["ProposalBody"];
        };
        /**
         * @description A brief for the AI Job Architect: what the role is for, in the person's own words (spec
         *     §7.7). Staff free text: it never appears in logs, Problem Details, or `audit_logs` details.
         */
        ArchitectRequest: {
            /** @description 1 to 4,000 characters. */
            brief: string;
        };
        /** @description Who acted. */
        AuditActor: {
            /**
             * Format: uuid
             * @description `null` for `system`.
             */
            id?: string | null;
            /** @description `user`, `api_key`, `candidate`, or `system`. */
            kind: string;
        };
        /** @description One row of the trail. */
        AuditLogEntry: {
            /** @description One of the actions of the spec, such as `consent.granted`. */
            action: string;
            actor: components["schemas"]["AuditActor"];
            /** Format: uuid */
            business_unit_id?: string | null;
            /** @description Typed per action: IDs, purposes, versions, and outcomes only, never personal data. */
            details: {
                [key: string]: unknown;
            };
            /** Format: uuid */
            id: string;
            /** Format: date-time */
            occurred_at: string;
            subject: components["schemas"]["AuditSubject"];
            /** @description The request ID of the request that caused it, when Veytor generated it. */
            trace_id?: string | null;
        };
        /** @description A page of the trail. */
        AuditLogList: {
            /** @description Newest first. */
            items: components["schemas"]["AuditLogEntry"][];
            /** @description Pass it as `cursor` for the next page; `null` on the last page. */
            next_cursor?: string | null;
        };
        /** @description What the action was about. */
        AuditSubject: {
            /** Format: uuid */
            id: string;
            /** @description Such as `candidate`. */
            kind: string;
        };
        /** @enum {string} */
        AuthenticityWarningCode: "hidden_text" | "prompt_injection" | "hidden_text_unchecked" | "delimiter_spoofing";
        BookSchedulingSlot: {
            reminder_channel: components["schemas"]["SchedulingReminderChannel"];
            /**
             * @description As received with the channel. Required for `whatsapp` and `sms`: a missing one is `422`
             *     and one that no longer matches is `409 reminder-destination-changed`. For `email` and
             *     `none`, a value other than `null` is `422`.
             */
            reminder_offer?: string | null;
            /** Format: date-time */
            starts_at: string;
            /** @description An IANA time zone name. */
            time_zone: string;
        };
        /** @description A business unit's branding. Every member is optional; unknown members are rejected. */
        BrandingConfigBody: {
            /** @description A color as `#RRGGBB`. */
            accent_color?: string;
            /** @description 1 to 120 characters. */
            display_name?: string;
        };
        /** @description One row of a breakdown. */
        BreakdownRow: {
            key: string;
            label?: string | null;
            values: {
                [key: string]: components["schemas"]["MetricValue"];
            };
        };
        /**
         * @description Why the chain does not verify.
         * @enum {string}
         */
        BrokenReasonBody: "sequence_gap" | "prev_hash_mismatch" | "row_hash_mismatch" | "payload_mismatch" | "payload_missing" | "head_mismatch";
        /** @description A bulk move can return a stage or pipeline conflict. */
        BulkPipelineMoveConflict: components["schemas"]["ProblemDetails"] & {
            /** @description Present for a stage conflict, with an entry for each stale application. */
            items?: components["schemas"]["StalePipelineApplication"][];
            /** @description Present for `offer-live`: every application a live offer holds. */
            offers?: components["schemas"]["LiveOfferApplication"][];
        };
        BulkStageMove: {
            /** Format: uuid */
            bulk_move_id: string;
            items: components["schemas"]["PipelineApplication"][];
        };
        BulkStageMoveItem: {
            /** Format: uuid */
            application_id: string;
            /** Format: int64 */
            expected_revision: number;
            /** Format: uuid */
            from_stage_id: string;
        };
        /** @description A business unit. */
        BusinessUnitBody: {
            archived: boolean;
            /** Format: date-time */
            archived_at?: string | null;
            branding_config: components["schemas"]["BrandingConfigBody"];
            /** @description ISO 3166-1 alpha-2. Selects the Country Pack. */
            country_code: string;
            /** Format: date-time */
            created_at: string;
            /** @description ISO 4217. */
            currency_code: string;
            distance_unit: components["schemas"]["DistanceUnitName"];
            /** Format: uuid */
            id: string;
            /** @description `true` when the unit is an RPO agency's external client. */
            is_external_client: boolean;
            name: string;
            /**
             * @description The address notices show as the controller's privacy contact, or `null`: notices then
             *     point to the privacy portal's review request.
             */
            privacy_contact_email?: string | null;
            /**
             * Format: int32
             * @description The unit's retention after a candidate's last activity, in days, or `null` for the
             *     Country Pack default. Each candidate's effective bounds and legal hold still apply.
             */
            retention_days?: number | null;
            /**
             * @description The organization tax ID for the country (EIN, VAT number, CNPJ, …), normalized, or
             *     `null`.
             */
            tax_id?: string | null;
        };
        /** @description Business units the caller can read. */
        BusinessUnitList: {
            /** @description By name. */
            business_units: components["schemas"]["BusinessUnitBody"][];
        };
        /** @description A business unit role. */
        BusinessUnitRoleInfo: {
            /** @description The edition that can assign it: `enterprise` for `client_reviewer`. */
            edition: components["schemas"]["EditionName"];
            id: components["schemas"]["BusinessUnitRoleName"];
        };
        /**
         * @description A business unit membership role.
         * @enum {string}
         */
        BusinessUnitRoleName: "recruiter" | "hiring_manager" | "interviewer" | "client_reviewer";
        CandidateApplications: {
            items: components["schemas"]["PipelineApplicationCard"][];
        };
        /** @description A candidate. */
        CandidateBody: {
            /**
             * Format: date-time
             * @description Set once by erasure. Every PII field is `null` from then on.
             */
            anonymized_at?: string | null;
            /** Format: uuid */
            business_unit_id: string;
            /**
             * @description The state of each consent purpose, from the consent ledger. Only the candidate changes
             *     it, in the privacy portal.
             */
            consents: components["schemas"]["ConsentSummary"];
            /** @description Country of residence, ISO 3166-1 alpha-2. Selects the second privacy profile. */
            country_code?: string | null;
            /** Format: date-time */
            created_at: string;
            /**
             * @description `null` when not given, once anonymized, or when masked for the caller (listed in
             *     `masked_fields`).
             */
            email?: string | null;
            /**
             * @description `null` once anonymized. Shortened to the given name and the last name's initial for a
             *     masked caller.
             */
            full_name?: string | null;
            /** Format: uuid */
            id: string;
            job_preferences: null | components["schemas"]["JobPreferences"];
            /**
             * Format: date-time
             * @description Set at creation and by every change to the record by staff.
             */
            last_activity_at: string;
            /**
             * @description The canonical form `https://www.linkedin.com/in/<slug>`. `null` when not given, once
             *     anonymized, or when masked for the caller (listed in `masked_fields`). Veytor never
             *     requests it.
             */
            linkedin_url?: string | null;
            locale: components["schemas"]["CandidateLocale"];
            /**
             * @description The fields masked for the caller, written as `null`. Always empty in the Community
             *     Edition; in the Enterprise Edition a `client_reviewer` of an external-client unit gets
             *     `email`, `phone`, `tax_id`, `linkedin_url`, `postal_code` and `job_preferences` here and a
             *     `full_name` shortened to the given name and the last name's initial.
             */
            masked_fields: string[];
            /**
             * @description E.164. `null` when not given, once anonymized, or when masked for the caller (listed in
             *     `masked_fields`).
             */
            phone?: string | null;
            /**
             * Format: date-time
             * @description When the phone was enrolled or last used to sign in. `null` for a phone that nobody proved
             *     or checked, and without a phone. A number staff typed is not enrolled.
             */
            phone_enrolled_at?: string | null;
            /**
             * Format: int32
             * @description Incremented by every write that changes or clears the phone. A staff statement that names
             *     the phone carries the value the user saw (`409 candidate.phone_changed` otherwise).
             */
            phone_revision: number;
            /**
             * @description In the form of the pack of the country of residence. `null` when not given, once
             *     anonymized, or when masked for the caller (listed in `masked_fields`).
             */
            postal_code?: string | null;
            privacy_notice?: null | components["schemas"]["PrivacyNoticeBody"];
            resume: null | components["schemas"]["CandidateResumeSummary"];
            /**
             * Format: date-time
             * @description When the candidate's data is due for anonymization: the effective privacy profile's
             *     retention after the last activity, or its legal hold when that is longer.
             */
            retention_until: string;
            tax_id?: null | components["schemas"]["TaxIdOnFile"];
        };
        CandidateContact: {
            anonymized: boolean;
            country_code: string | null;
            /** @description Null when the candidate has no email, or the caller may not see it. */
            email: string | null;
            full_name: string;
            /** Format: uuid */
            id: string;
            linkedin_url: string | null;
            masked_fields: string[];
            phone: string | null;
        };
        CandidateDocumentDownload: {
            /** Format: date-time */
            expires_at: string;
            /** Format: uri */
            url: string;
        };
        CandidateDocumentItem: {
            /** Format: uuid */
            application_id: string | null;
            /** @description False exactly when the download route answers `403` to this viewer for masking. */
            can_download: boolean;
            channel: components["schemas"]["ResumeDocumentChannel"];
            content_kind: components["schemas"]["ApplicationFileType"];
            /** Format: date-time */
            created_at: string;
            /**
             * @description Null for a viewer who does not see candidate PII, and for an uploaded name that is empty
             *     without its control and format characters.
             */
            file_name: string | null;
            /** Format: uuid */
            id: string;
            kind: components["schemas"]["CandidateDocumentKind"];
            posted_by: null | components["schemas"]["PostingPrincipal"];
            requested_job: null | components["schemas"]["RequestedJobReference"];
            review_status: components["schemas"]["ResumeDocumentReviewStatus"];
            sender_authentication: null | components["schemas"]["SenderAuthentication"];
            /** Format: int64 */
            size_bytes: number;
            /**
             * Format: uuid
             * @description Null unless Fast Apply sent the document.
             */
            submission_id: string | null;
        };
        /** @enum {string} */
        CandidateDocumentKind: "resume";
        CandidateDocumentList: {
            /** @description Newest first. */
            items: components["schemas"]["CandidateDocumentItem"][];
        };
        /** @description The schema of the document assembled by the registered candidate data providers. */
        CandidateExport: {
            ai_evaluations: components["schemas"]["ExportEvaluation"][];
            /** @description The match scores of the candidate's applications. */
            application_fit_evaluations: components["schemas"]["ExportFitEvaluation"][];
            application_submissions: components["schemas"]["ExportSubmission"][];
            applications: components["schemas"]["ExportApplication"][];
            candidate: components["schemas"]["ExportCandidate"];
            consents: components["schemas"]["ExportConsent"][];
            controller: components["schemas"]["PortalController"];
            files: components["schemas"]["ExportFile"][];
            /** @description The explanations of those match scores. */
            fit_explanations: components["schemas"]["ExportFitExplanation"][];
            /** @description Always `talvoro.candidate-export`. */
            format: string;
            /** Format: date-time */
            generated_at: string;
            inbound_email_receipts: components["schemas"]["ExportInboundEmail"][];
            /** @description The offers sent to the candidate's current contact. */
            offers: components["schemas"]["ExportOffer"][];
            /** @description Present only when `offers_status` is `partial`. */
            offers_note?: string;
            offers_status: components["schemas"]["ExportOffersStatus"];
            omitted: components["schemas"]["ExportOmission"][];
            requests: components["schemas"]["ExportRequest"][];
            resume_parses: components["schemas"]["ExportResumeParse"][];
            scorecards: components["schemas"]["ScorecardExport"];
            screenings: components["schemas"]["ExportScreening"][];
            /** @description `complete`, or `partial` when `omitted` or `offers_status` says that something was left out. */
            status: string;
            talent_pool: components["schemas"]["ExportTalentPool"];
            /** Format: int32 */
            version: number;
        };
        /** @description A page of a business unit's candidates. */
        CandidateList: {
            /** @description Newest first. */
            items: components["schemas"]["CandidateBody"][];
            /** @description Pass it as `cursor` for the next page; `null` on the last page. */
            next_cursor?: string | null;
        };
        /**
         * @description The language of a candidate's emails and notices.
         * @enum {string}
         */
        CandidateLocale: "en-US" | "pt-BR";
        /** @description The candidate response's `resume` member. */
        CandidateResumeSummary: {
            authenticity_warning: boolean;
            /** Format: uuid */
            latest_parse_id: string | null;
            /** Format: int32 */
            pending_review_count: number;
            status: null | components["schemas"]["ResumeParseStatus"];
        };
        CareerSiteBlock: {
            cta_label: string;
            headline: string;
            /** Format: uuid */
            id?: string;
            subheadline: string;
            /** @enum {string} */
            type: "hero";
        } | {
            /** Format: uuid */
            id?: string;
            items: components["schemas"]["CareerSiteStat"][];
            /** @enum {string} */
            type: "stats_strip";
        } | {
            /** Format: uuid */
            id?: string;
            items: components["schemas"]["CareerSiteFeature"][];
            title: string;
            /** @enum {string} */
            type: "culture_values";
        } | {
            /** Format: uuid */
            id?: string;
            items: components["schemas"]["CareerSiteFeature"][];
            title: string;
            /** @enum {string} */
            type: "benefits_grid";
        } | {
            /** Format: uuid */
            id?: string;
            items: components["schemas"]["CareerSiteTestimonial"][];
            title: string;
            /** @enum {string} */
            type: "team_testimonials";
        } | {
            filters: components["schemas"]["CareerSiteRoleFilters"];
            /** Format: uuid */
            id?: string;
            title: string;
            /** @enum {string} */
            type: "open_roles_board";
        } | {
            /** Format: uuid */
            id?: string;
            items: components["schemas"]["CareerSiteQuestion"][];
            title: string;
            /** @enum {string} */
            type: "faq_accordion";
        } | {
            button_label: string;
            headline: string;
            /** Format: uuid */
            id?: string;
            /** @enum {string} */
            type: "cta_banner";
        };
        CareerSiteDocument: {
            blocks: components["schemas"]["CareerSiteBlock"][];
            theme: components["schemas"]["CareerSiteTheme"];
            /** Format: int32 */
            version: number;
        };
        CareerSiteFeature: {
            description: string;
            icon: components["schemas"]["CareerSiteIcon"];
            title: string;
        };
        /** @enum {string} */
        CareerSiteFontPair: "veytor" | "system_sans" | "system_serif";
        /** @enum {string} */
        CareerSiteIcon: "award" | "book_open" | "briefcase" | "calendar" | "clock" | "coffee" | "compass" | "globe" | "graduation_cap" | "handshake" | "heart" | "heart_pulse" | "house" | "laptop" | "leaf" | "lightbulb" | "map_pin" | "rocket" | "shield" | "sparkles" | "star" | "target" | "users" | "wallet";
        CareerSiteJobFacets: {
            countries: string[];
            departments: string[];
        };
        CareerSitePalette: {
            adjusted: boolean;
            on_primary: string;
            primary: string;
        };
        CareerSitePromptEntry: {
            /** Format: date-time */
            at: string;
            /** Format: uuid */
            author_user_id: string;
            kind: components["schemas"]["CareerSitePromptKind"];
            prompt: string;
        };
        /** @enum {string} */
        CareerSitePromptKind: "generate" | "refine";
        CareerSitePublishConflict: components["schemas"]["ProblemDetails"] & {
            /**
             * Format: uuid
             * @description Present for a stale publication expectation. Null means no publication exists.
             */
            current_published_revision_id?: string | null;
        };
        CareerSiteQuestion: {
            answer: string;
            question: string;
        };
        CareerSiteRevision: components["schemas"]["CareerSiteRevisionMetadata"] & {
            document: components["schemas"]["CareerSiteDocument"];
            prompt_history: components["schemas"]["CareerSitePromptEntry"][];
        };
        CareerSiteRevisionListItem: components["schemas"]["CareerSiteRevisionMetadata"] & {
            /** @description The prompt that produced this revision. Manual saves have no prompt. */
            prompt: string | null;
        };
        CareerSiteRevisionMetadata: {
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            created_by: string;
            /** Format: uuid */
            id: string;
            language: components["schemas"]["JobLanguageName"];
            palette: components["schemas"]["CareerSitePalette"];
            /** Format: uuid */
            parent_revision_id: string | null;
            /** Format: date-time */
            published_at: string | null;
            status: components["schemas"]["CareerSiteRevisionStatus"];
        };
        CareerSiteRevisionPage: {
            items: components["schemas"]["CareerSiteRevisionListItem"][];
            next_cursor: string | null;
        };
        /** @enum {string} */
        CareerSiteRevisionStatus: "draft" | "published" | "archived";
        CareerSiteRoleFilters: {
            country: boolean;
            department: boolean;
        };
        CareerSiteSettings: {
            career_site_slug: string | null;
            /** Format: uuid */
            latest_revision_id: string | null;
            /** Format: uri */
            public_url: string | null;
            /** Format: uuid */
            published_revision_id: string | null;
            surfaces: components["schemas"]["CareerSiteSurfaces"];
        };
        CareerSiteStat: {
            label: string;
            value: string;
        };
        CareerSiteSurface: {
            body_text: string;
            surface: string;
        };
        CareerSiteSurfaces: {
            dark: components["schemas"]["CareerSiteSurface"];
            light: components["schemas"]["CareerSiteSurface"];
        };
        CareerSiteTestimonial: {
            author_name: string;
            author_role: string;
            quote: string;
        };
        CareerSiteTheme: {
            brand_primary_color: string;
            font_pair: components["schemas"]["CareerSiteFontPair"];
            /** Format: uri */
            logo_url: string | null;
            theme_mode: components["schemas"]["CareerSiteThemeMode"];
        };
        /** @enum {string} */
        CareerSiteThemeMode: "light" | "dark";
        ChainHead: {
            /** Format: int64 */
            chain_seq: number;
            row_hash: string;
        };
        /** @description The chain head: the organization's last entry. */
        ChainHeadBody: {
            /**
             * Format: int64
             * @description `0` before the first entry.
             */
            chain_seq: number;
            /** @description 64 lowercase hex digits; 32 zero bytes before the first entry. */
            row_hash: string;
        };
        ChainVerification: {
            broken_reason: string | null;
            /** Format: int64 */
            entries: number;
            /** Format: int64 */
            erased_entries: number;
            /** Format: uuid */
            first_broken_entry_id: string | null;
            head: components["schemas"]["ChainHead"];
            verified: boolean;
        };
        /** @description The body of a reschedule and of a cancel. */
        ChangeSchedulingBooking: {
            /** Format: uuid */
            booking_id: string;
        };
        /** @description One readiness check result. It never carries the failure's cause. */
        Check: {
            /** @description The dependency checked: `database`, `migrations`, or `storage` (when configured). */
            name: string;
            status: components["schemas"]["CheckStatus"];
        };
        /** @enum {string} */
        CheckStatus: "pass" | "fail";
        /** @description Where a statement was found. The quote is the source's own text. */
        Citation: {
            /** Format: int32 */
            end: number;
            /** Format: int32 */
            page: number;
            quote: string;
            /** @enum {string} */
            source_type: "resume";
            /** Format: int32 */
            start: number;
        } | {
            /** Format: int64 */
            end_ms: number;
            quote: string;
            /** @enum {string} */
            source_type: "transcript";
            /** Format: int64 */
            start_ms: number;
        };
        /** @description The four lanes of the day. */
        CodeChannelLanes: {
            confirm: components["schemas"]["LaneUsage"];
            notice: components["schemas"]["LaneUsage"];
            public: components["schemas"]["LaneUsage"];
            recovery: components["schemas"]["LaneUsage"];
        };
        /** @description The code channel as staff see it: configuration, the day, and the four lanes. */
        CodeChannelStatus: {
            /** @description The organization has a messaging account for the code channel. */
            channel_configured: boolean;
            /** Format: int64 */
            daily_ceiling: number;
            /**
             * Format: date
             * @description The UTC day the counters and the raise belong to.
             */
            day: string;
            /**
             * Format: int64
             * @description Unclaimed pending privacy notices still within their delivery window across all units.
             */
            deferred_privacy_notices: number;
            lanes: components["schemas"]["CodeChannelLanes"];
            /** @description The career form offers the phone as a key (the channel; it reads no counter). */
            phone_form: boolean;
            /** @description The portal offers phone sign-in (the channel; it reads no counter). */
            phone_sign_in: boolean;
            /**
             * Format: int64
             * @description `daily_ceiling` plus today's staff raise.
             */
            today_ceiling: number;
        };
        ComplianceAiAuditEntry: {
            /** Format: uuid */
            business_unit_id: string;
            /** Format: uuid */
            candidate_id: string;
            /** Format: int64 */
            chain_seq: number;
            /** Format: int32 */
            chain_version: number;
            /** Format: uuid */
            consent_id: string;
            feature: string;
            /** Format: uuid */
            id: string;
            /** @description A keyed digest for comparison only. The verifier cannot recompute it from stored data. */
            input_digest_comparison_only: string;
            llm_purpose: string;
            model: string;
            /** Format: date-time */
            occurred_at: string;
            payload_digest: string;
            payload_erased: boolean;
            prev_hash: string;
            prompt_version: string;
            provider: string;
            purpose: string | null;
            request_id: string | null;
            row_hash: string;
            /** @description The ranking settings of a talent pool entry. */
            talent_search?: components["schemas"]["TalentSearchWeightsBody"];
            /**
             * Format: uuid
             * @description Null on a score computed from stored embeddings and on a `talent.search` entry.
             */
            usage_record_id: string | null;
            weights: components["schemas"]["CriterionWeight"][];
        };
        /**
         * @description The legal guardrail's findings on the job's current content, computed on every read with the
         *     rules of the running build.
         */
        ComplianceBody: {
            /** @description Whether any finding is `block`. */
            blocking: boolean;
            /**
             * @description In field order (title, description, criteria, knockout questions, city, then location
             *     and pay), then by `start`, then by rule ID.
             */
            findings: components["schemas"]["FindingBody"][];
            /** @description The guardrail rule set the findings come from, such as `jr1-0123456789abcdef`. */
            rules_version: string;
        };
        /** @description What to export. */
        ComplianceExportBody: {
            /**
             * Format: uuid
             * @description Only this business unit. Absent: the whole organization.
             */
            business_unit_id?: string | null;
            /**
             * Format: date-time
             * @description The start of the period, inclusive (RFC 3339).
             */
            from: string;
            /** @description `dpo` or `eu_ai_act`. Any other value, `fcra` included, is `422`. */
            pack: string;
            /**
             * Format: date-time
             * @description The end of the period, exclusive (RFC 3339). Must be after `from`.
             */
            to: string;
        };
        /** @description A complete compliance pack. The `pack` field identifies the document shape. */
        ComplianceExportDocument: components["schemas"]["DpoDocument"] | components["schemas"]["EuAiActDocument"];
        /**
         * @description The candidate confirms a request that waits for an identity check, after signing in with an
         *     email link.
         */
        ConfirmRequest: {
            /** @description Must be `true`. */
            confirm: boolean;
            /** @description Reference from the displayed overview; required after session authentication. */
            session_reference: string;
        };
        ConfirmScreeningRecipient: {
            confirmation?: boolean | null;
        };
        ConfirmationEmailUsage: {
            /** Format: int32 */
            daily_ceiling: number;
            /** Format: date */
            day: string;
            /** Format: date-time */
            reached_at: string | null;
            /** Format: int64 */
            sent: number;
        };
        /**
         * @description What the candidate did, as the ledger recorded it.
         * @enum {string}
         */
        ConsentActionBody: "granted" | "withdrawn" | "expired";
        /** @description A consent decision, with the notice the candidate saw. */
        ConsentDecision: {
            action: components["schemas"]["ConsentDecisionAction"];
            /** @description The `sha256` of the purpose's notice the candidate read. */
            notice_sha256: string;
            /**
             * Format: int32
             * @description The `version` of the purpose's notice the candidate read.
             */
            notice_version: number;
            /** @description Reference from the displayed overview; required after session authentication. */
            session_reference: string;
        };
        /**
         * @description Grant or withdraw.
         * @enum {string}
         */
        ConsentDecisionAction: "grant" | "withdraw";
        /** @description A purpose's state after a decision, with the receipt of its latest ledger row. */
        ConsentDecisionResult: {
            /** Format: date-time */
            expires_at?: string | null;
            purpose: components["schemas"]["PurposeBody"];
            receipt?: null | components["schemas"]["ConsentReceipt"];
            /** Format: date-time */
            since?: string | null;
            status: components["schemas"]["ConsentStatusBody"];
        };
        /** @description A consent receipt: everything the candidate needs to prove what they agreed to. */
        ConsentReceipt: {
            action: components["schemas"]["ConsentActionBody"];
            business_unit_name: string;
            /** Format: uuid */
            consent_id: string;
            /** Format: date-time */
            expires_at?: string | null;
            notice: components["schemas"]["ReceiptNoticeBody"];
            /** Format: date-time */
            occurred_at: string;
            organization_name: string;
            purpose: components["schemas"]["PurposeBody"];
        };
        /** @description The state of one purpose, as staff see it. */
        ConsentStateBody: {
            /**
             * Format: date-time
             * @description When an active grant expires (`talent_pool`). `null` otherwise.
             */
            expires_at?: string | null;
            /**
             * Format: date-time
             * @description Since when the status holds. `null` for `none`.
             */
            since?: string | null;
            status: components["schemas"]["ConsentStatusBody"];
        };
        /**
         * @description The state of one consent purpose.
         * @enum {string}
         */
        ConsentStatusBody: "active" | "withdrawn" | "expired" | "none";
        /** @description The state of every purpose, from the consent ledger. */
        ConsentSummary: {
            ai_scoring: components["schemas"]["ConsentStateBody"];
            interview_recording: components["schemas"]["ConsentStateBody"];
            talent_pool: components["schemas"]["ConsentStateBody"];
        };
        ConsentTotals: {
            /** Format: int64 */
            expired: number;
            /** Format: int64 */
            granted: number;
            notice_pack_id: string;
            /** Format: int32 */
            notice_version: number;
            purpose: string;
            /** Format: int64 */
            withdrawn: number;
        };
        /** @description A contract type of a country pack. */
        ContractTypeInfo: {
            /** @description Stable English `snake_case`, unique within the pack, such as `clt`. */
            id: string;
            /** @description The `en-US` label. Other locales come from the frontend's locale bundles, by pack and ID. */
            label: string;
        };
        /** @description One country's pack, regional defaults, and organization tax ID kind. */
        Country: {
            /** @description ISO 3166-1 alpha-2, such as `BR`. */
            code: string;
            /** @description The default ISO 4217 currency of a new business unit, such as `BRL`. */
            currency_code: string;
            /** @description The default distance unit of a new business unit. */
            distance_unit: components["schemas"]["DistanceUnitName"];
            organization_tax_id_kind?: null | components["schemas"]["TaxIdKindInfo"];
            /** @description The country pack that holds the country's rules: `us`, `eu`, `br`, or `generic`. */
            pack_id: string;
        };
        /** @description What a job located in a country may state. */
        CountryJobProfile: {
            /**
             * @description The contract types of the pack, in the pack's order. A job's `contract_type` is one of
             *     these IDs.
             */
            contract_types: components["schemas"]["ContractTypeInfo"][];
            /** @description The languages a job's content may be written in. */
            languages: components["schemas"]["JobLanguageName"][];
            /** @description The country pack that holds the country's rules: `us`, `eu`, `br`, or `generic`. */
            pack: string;
            /** @description When a job in the country must state a salary range. */
            pay_transparency: components["schemas"]["PayTransparencyBody"];
            /**
             * @description The legal guardrail's rule set of this build, such as `jr1-0123456789abcdef`. It changes
             *     whenever a rule, a phrase, or the matching changes.
             */
            rules_version: string;
        };
        /** @description Every officially assigned ISO 3166-1 alpha-2 code with its pack and defaults. */
        CountryList: {
            /** @description In alphabetical order of `code`. */
            countries: components["schemas"]["Country"][];
        };
        /** @description A country's privacy profile, without notice texts. */
        CountryPrivacyProfile: {
            /** @description ISO 3166-1 alpha-2, such as `DE`. */
            country_code: string;
            /**
             * Format: int32
             * @description Days after last activity during which records must be kept. An erasure requested in this
             *     period is scheduled for its end.
             */
            legal_hold_days: number;
            /** @description The privacy notice and one notice per consent purpose, in that order. */
            notices: components["schemas"]["NoticeVersion"][];
            /** @description The country pack that holds the country's rules: `us`, `eu`, `br`, or `generic`. */
            pack_id: string;
            /** @description How many calendar days a request for each right may take to answer. */
            response_days: components["schemas"]["RightsResponseDays"];
            /** @description How long a candidate's data is kept after their last activity. */
            retention: components["schemas"]["RetentionDays"];
            /**
             * Format: int32
             * @description How many months a talent pool consent lasts before the candidate must renew it.
             */
            talent_pool_validity_months: number;
        };
        /** @description A new API key. */
        CreateApiKey: {
            /**
             * Format: date-time
             * @description An RFC 3339 timestamp in the future; absent or `null` for a key that does not expire.
             */
            expires_at?: string | null;
            grant: components["schemas"]["CreateApiKeyGrant"];
            /**
             * @description Makes this the unit's inbound relay key, which holds no permission and reaches only
             *     `POST …/inbound-email`. Needs a business unit grant; one unit has at most one that is not
             *     revoked.
             */
            inbound_email_relay?: boolean;
            /**
             * @description 1 to 80 characters after trimming, unique among the organization's keys that are not
             *     revoked.
             */
            name: string;
        };
        /** @description Organization-wide `admin` or one supported role in a business unit. */
        CreateApiKeyGrant: {
            /**
             * Format: uuid
             * @description The unit of a business unit role; absent or `null` for `admin`.
             */
            business_unit_id?: string | null;
            role: components["schemas"]["CreateApiKeyRole"];
        };
        /**
         * @description The roles that either edition can issue to an API key.
         * @enum {string}
         */
        CreateApiKeyRole: "admin" | "recruiter" | "hiring_manager" | "interviewer";
        /** @description A new business unit. */
        CreateBusinessUnit: {
            branding_config?: null | components["schemas"]["BrandingConfigBody"];
            /** @description ISO 3166-1 alpha-2, uppercase. */
            country_code: string;
            /** @description ISO 4217. Defaults to the country's currency. */
            currency_code?: string | null;
            distance_unit?: null | components["schemas"]["DistanceUnitName"];
            /** @description Default `false`. */
            is_external_client?: boolean | null;
            /**
             * @description 1 to 120 characters after trimming; unique per organization, case-insensitively, among
             *     active units.
             */
            name: string;
            /** @description The organization tax ID of the country, validated by its Country Pack. */
            tax_id?: string | null;
        };
        /** @description A new candidate. */
        CreateCandidate: {
            /** @description Country of residence, ISO 3166-1 alpha-2, uppercase. */
            country_code?: string | null;
            /**
             * @description A valid address; stored lowercased. Unique in the business unit among candidates who are
             *     not anonymized. A candidate has at least one of `email`, `phone`, `tax_id` and
             *     `linkedin_url`; with none the request is `422 candidate.identity_required`.
             */
            email?: string | null;
            /** @description 1 to 200 characters after trimming. */
            full_name: string;
            /** @description Contract type IDs come from the pack of `country_code`, else of the unit's country. */
            job_preferences?: components["schemas"]["JobPreferences"];
            /**
             * @description A LinkedIn profile URL, such as `https://www.linkedin.com/in/name`. Stored in its
             *     canonical form and unique in the business unit among candidates who are not anonymized.
             */
            linkedin_url?: string | null;
            locale?: null | components["schemas"]["CandidateLocale"];
            /**
             * @description A phone number. Stored in E.164, such as `+14155550123`; a national number is read in
             *     `phone_country_code`, else `country_code`, else the unit's country. Unique in the
             *     business unit among candidates who are not anonymized.
             */
            phone?: string | null;
            /** @description The country a national `phone` is read in, ISO 3166-1 alpha-2, uppercase. Not stored. */
            phone_country_code?: string | null;
            /** @description A postal code of `country_code`, else of the unit's country, stored in that pack's form. */
            postal_code?: string | null;
            tax_id?: null | components["schemas"]["TaxIdRequest"];
        };
        /** @description A new invitation. */
        CreateInvitation: {
            /** @description Trimmed and compared case-insensitively. */
            email: string;
            locale?: null | components["schemas"]["NoticeLocaleName"];
            /** @description For `member` invitations: the business unit roles the person gets. Default none. */
            memberships?: components["schemas"]["MembershipBody"][];
            /** @description Inviting an owner needs `owners.manage`. */
            org_role: components["schemas"]["OrgRoleName"];
        };
        /**
         * @description A new draft job. Only `title` is required; everything else is checked when given, and
         *     completeness is checked at submission.
         */
        CreateJob: {
            /** @description Only `off` exists. */
            autopilot_mode?: string | null;
            /** @description A contract type ID of the pack of `location_country_code`. */
            contract_type?: string | null;
            /** @description ISO 4217. Default: the business unit's currency. */
            currency?: string | null;
            /** @description 1 to 80 characters after trimming. */
            department?: string | null;
            /** @description Plain text, at most 20,000 characters. */
            description?: string | null;
            /** @description At most 10. */
            knockout_questions?: components["schemas"]["KnockoutQuestionRequest"][] | null;
            language?: null | components["schemas"]["JobLanguageName"];
            /** @description 1 to 120 characters after trimming. */
            location_city?: string | null;
            /** @description ISO 3166-1 alpha-2, uppercase. Default: the business unit's country. */
            location_country_code?: string | null;
            /** @description A postal code of `location_country_code`, stored in its pack's form. */
            location_postal_code?: string | null;
            /** @description ISO 3166-2, a subdivision of `location_country_code`, such as `US-CO`. */
            location_subdivision_code?: string | null;
            /** @description 1 to 100 openings. Default: one opening without a target start date. */
            openings?: components["schemas"]["OpeningRequest"][] | null;
            requirements_json?: null | components["schemas"]["RequirementsRequest"];
            /** Format: int64 */
            salary_max_cents?: number | null;
            /**
             * Format: int64
             * @description Minor units of `currency`. Both bounds or neither; `0 ≤ min ≤ max ≤ 100000000000`.
             */
            salary_min_cents?: number | null;
            salary_period?: null | components["schemas"]["SalaryPeriodName"];
            scorecard_template?: null | components["schemas"]["ScorecardTemplateRequest"];
            /** @description 1 to 200 characters after trimming. */
            title: string;
            workplace_type?: null | components["schemas"]["WorkplaceTypeName"];
        };
        /** @description A new MCP key. */
        CreateMcpKey: {
            /** @description The signed-in user's password. */
            current_password: string;
            /**
             * Format: date-time
             * @description An RFC 3339 timestamp after now and at most 90 days ahead.
             */
            expires_at: string;
            /** @description 1 to 80 characters after trimming. Names need not be unique. */
            name: string;
        };
        /** @description An account to create. */
        CreateMessagingAccount: {
            /**
             * @description WhatsApp: the access token. SMS: the auth token, which also signs its webhooks. 1 to 4096
             *     characters. Write-only.
             */
            access_secret: string;
            /** @description 1 to 80 characters. */
            display_name: string;
            kind: components["schemas"]["MessagingAccountKind"];
            /**
             * @description WhatsApp: the WhatsApp Business Account ID (digits). SMS: the Twilio account SID (`AC` and
             *     32 hexadecimal characters). A provider account belongs to one organization.
             */
            provider_account_id: string;
            /** @description WhatsApp: the Cloud API phone number ID (digits). SMS: the sending number in E.164. */
            sender_id: string;
            templates?: null | components["schemas"]["MessagingTemplates"];
            /**
             * @description WhatsApp: the app secret that signs webhooks; required. Not allowed for `sms`. 1 to 4096
             *     characters. Write-only.
             */
            webhook_secret?: string | null;
        };
        CreatePipelineApplication: {
            /** Format: uuid */
            candidate_id: string;
        };
        CreatePipelineStage: {
            /**
             * Format: uuid
             * @description Place the stage first when omitted or null.
             */
            after_stage_id?: string | null;
            name: string;
            /**
             * Format: uuid
             * @description Reuse this key to recover the stage from the same create attempt.
             */
            request_key?: string | null;
        };
        CreateResumeParse: {
            /** Format: uuid */
            document_id: string;
        };
        CreateReviewRequest: {
            /**
             * Format: uuid
             * @description Optional for human review. Must identify an evaluation of this candidate.
             */
            ai_audit_entry_id?: string | null;
            kind: components["schemas"]["ReviewKind"];
            /** @description Required for a review or a dispute; absent for an export or an erasure. */
            message?: string | null;
            /** @description Reference from the displayed overview; required after session authentication. */
            session_reference: string;
        };
        CreateWebhookEndpoint: {
            /** @description At most 200 characters. */
            description?: string | null;
            /** @description Default `true`. */
            enabled?: boolean | null;
            events: string[];
            /** @description An absolute `https` URL of at most 2,048 characters. */
            url: string;
        };
        /** @description A created API key and the full key, shown this once. */
        CreatedApiKey: {
            api_key: components["schemas"]["ApiKeyBody"];
            /**
             * @description `tlv_<key_id>_<secret>`, returned only in this response:
             *     it is never stored or shown again.
             */
            key: string;
        };
        /** @description The principal that created a job. */
        CreatedByBody: {
            /**
             * Format: uuid
             * @description The user's or the API key's ID.
             */
            id: string;
            kind: components["schemas"]["PrincipalKind"];
        };
        /** @description A created MCP key with the full key, shown this once. */
        CreatedMcpKey: {
            /** Format: date-time */
            created_at: string;
            /** @description `tlv_<key_id>`: identifies the key and cannot authenticate. */
            display_prefix: string;
            /** Format: date-time */
            expires_at: string;
            /** Format: uuid */
            id: string;
            /** @description `tlv_<key_id>_<secret>`, returned only in this response. */
            key: string;
            name: string;
        };
        /** @description A created account. `verify_token` is shown in this response only. */
        CreatedMessagingAccount: components["schemas"]["MessagingAccount"] & {
            /**
             * @description WhatsApp only: the token of the webhook subscription handshake, generated by the server
             *     (32 random bytes, base64url). Set it as the verify token of the webhook in the Meta app.
             *     It is never shown again.
             */
            verify_token?: string;
        };
        /** @description A weighted criterion. */
        CriterionBody: {
            description: string;
            /** Format: uuid */
            id: string;
            must_have: boolean;
            name: string;
            /**
             * Format: int32
             * @description 1 to 100; the weights of a job's criteria sum to 100.
             */
            weight: number;
        };
        /** @description A weighted criterion as a request gives it. */
        CriterionRequest: {
            /** @description At most 500 characters. */
            description?: string;
            /**
             * Format: uuid
             * @description Assigned when missing; keep it to keep the criterion's identity.
             */
            id?: string | null;
            must_have?: boolean;
            /** @description 1 to 120 characters after trimming. */
            name: string;
            /**
             * Format: int64
             * @description 1 to 100. The weights of a job's criteria sum to exactly 100.
             */
            weight: number;
        };
        CriterionWeight: {
            /**
             * Format: uuid
             * @description The criterion's ID on an entry that records it by ID; null on one that recorded only a
             *     name.
             */
            criterion_id?: string | null;
            /** @description The job's name for the criterion. The ID once the evaluation was erased. */
            name: string;
            /** Format: int32 */
            weight: number;
        };
        CurrentOffer: components["schemas"]["OfferState"] | components["schemas"]["ExpiredOfferState"];
        /** @description What the holder of a screening link reads. It names no candidate, question, or ID. */
        CurrentScreening: {
            /** @description `pending`, `granted`, or `declined`. */
            ai_review: string;
            /** @description `number_unverified`, when a choice of AI review could not be recorded. */
            ai_review_refusal: string | null;
            channel: string;
            job_title: string;
            /** @description `en-US` or `pt-BR`. */
            locale: string;
            notices: components["schemas"]["ScreeningPageNotice"][];
            /** @description False once the screening has ended. */
            open: boolean;
            organization_name: string;
            privacy_contact_email: string | null;
            privacy_portal_url: string;
        };
        DeadlineAdherence: {
            kind: string;
            /** Format: int64 */
            resolved_late: number;
            /** Format: int64 */
            resolved_on_time: number;
            /** Format: int64 */
            total: number;
            /** Format: int64 */
            unresolved_overdue: number;
            /** Format: int64 */
            unresolved_within_deadline: number;
        };
        /** @description A number of hundredths. No floating point takes part in making or printing one. */
        Decimal2: string;
        DeclineOfferRequest: {
            note?: string | null;
            reason: components["schemas"]["OfferDeclineReason"];
        };
        DesiredPay: {
            currency: string;
            /**
             * Format: int64
             * @description Minor units of `currency`.
             */
            min_cents: number;
            period: components["schemas"]["SalaryPeriodName"];
        };
        /**
         * @description The answer to a knockout question that does not meet the requirement.
         * @enum {string}
         */
        DisqualifyingAnswerName: "yes" | "no";
        Distance: {
            source: components["schemas"]["DistanceSource"];
            unit: components["schemas"]["DistanceUnit"];
            /**
             * Format: double
             * @description One decimal.
             */
            value: number;
        };
        /** @enum {string} */
        DistanceSource: "candidate" | "resume";
        /** @enum {string} */
        DistanceUnit: "km" | "mi";
        /**
         * @description A distance unit.
         * @enum {string}
         */
        DistanceUnitName: "km" | "mi";
        /** @enum {string} */
        DmarcResult: "pass";
        /** @enum {string} */
        DocumentReviewDecision: "accept" | "reject";
        DpoDocument: components["schemas"]["ExportMetadata"] & {
            consent_ledger: components["schemas"]["ConsentTotals"][];
            erasures: components["schemas"]["ErasureReport"];
            pack: components["schemas"]["DpoPack"];
            privacy_requests: components["schemas"]["PrivacyRequestReport"];
            retention_settings: components["schemas"]["RetentionSetting"][];
        };
        /** @enum {string} */
        DpoPack: "dpo";
        DrilldownApplication: {
            /** Format: uuid */
            application_id: string;
            /** Format: uuid */
            business_unit_id: string;
            candidate: components["schemas"]["DrilldownCandidate"];
            /** Format: date-time */
            created_at: string;
            current_stage: components["schemas"]["DrilldownStage"];
            /**
             * Format: date-time
             * @description The time the bar counts: the hire for hires, the creation otherwise.
             */
            event_at: string;
            job: components["schemas"]["DrilldownJob"];
            source: string;
        };
        DrilldownCandidate: {
            anonymized: boolean;
            /** @description `null` for an anonymized candidate, or when the caller sees the name masked. */
            display_name?: string | null;
            /** Format: uuid */
            id: string;
        };
        DrilldownJob: {
            /** Format: uuid */
            id: string;
            title: string;
        };
        DrilldownStage: {
            category: string;
            default_key?: string | null;
            /** Format: uuid */
            id: string;
            name?: string | null;
        };
        /** @enum {string} */
        DuplicateHintKey: "tax_id" | "linkedin_url" | "phone";
        /** @description The edition shown before sign-in. */
        EditionInfo: {
            edition: components["schemas"]["EditionName"];
        };
        /**
         * @description The build's edition.
         * @enum {string}
         */
        EditionName: "community" | "enterprise";
        /** @description The identity statement of a user who checked the person and their phone. */
        EnrollPhone: {
            /** @description Must be `true`: the user checked the person's identity. */
            identity_checked: boolean;
            /** @description Must be `true`: the user checked that the person holds the candidate's current phone. */
            phone_checked: boolean;
            /**
             * Format: int32
             * @description The `phone_revision` the user saw on the candidate page.
             */
            phone_revision: number;
            /**
             * Format: date
             * @description The day the person was checked, from the candidate's creation through today.
             */
            received_on: string;
            /**
             * @description `in_person`, `phone_call`, `letter`, or `other`.
             * @example in_person
             */
            received_via: string;
        };
        /**
         * @description An Enterprise module a license can enable.
         * @enum {string}
         */
        EnterpriseModule: "sso_saml" | "white_label_rpo" | "outcome_ledger" | "enterprise_country_packs" | "advanced_compliance_exports";
        /** @description The erasure receipt. Erasing again returns the same receipt. */
        ErasureBody: {
            /**
             * Format: date-time
             * @description When the personal data was erased; absent while the erasure is scheduled.
             */
            erased_at?: string | null;
            /**
             * Format: date-time
             * @description When a scheduled erasure runs: the end of the legal hold. Absent otherwise.
             */
            execute_after?: string | null;
            /** @description What this erasure does not reach. The same sentence whatever the data. */
            notice: string;
            /**
             * Format: uuid
             * @description The erasure request in the privacy request register.
             */
            request_id: string;
            status: components["schemas"]["ErasureStatusBody"];
        };
        ErasureCount: {
            action: string;
            /** Format: int64 */
            total: number;
        };
        ErasureEvent: {
            action: string;
            /** Format: uuid */
            audit_entry_id: string;
            /** Format: uuid */
            business_unit_id: string | null;
            /** Format: uuid */
            candidate_id: string | null;
            /** Format: int64 */
            objects: number;
            /** Format: date-time */
            occurred_at: string;
            /** Format: uuid */
            request_id: string | null;
        };
        ErasureReport: {
            counts: components["schemas"]["ErasureCount"][];
            events: components["schemas"]["ErasureEvent"][];
        };
        /** @description The confirmation every erasure needs: erasure cannot be undone. */
        ErasureRequest: {
            /** @description Must be `true`. */
            confirm: boolean;
        };
        /**
         * @description Whether the erasure happened or waits for the end of a legal hold.
         * @enum {string}
         */
        ErasureStatusBody: "completed" | "scheduled";
        EuAiActDocument: components["schemas"]["ExportMetadata"] & {
            ai_audit_log: components["schemas"]["AiAuditLog"];
            ai_notice_versions: components["schemas"]["ConsentTotals"][];
            chain_verification: components["schemas"]["ChainVerification"];
            human_review: components["schemas"]["HumanReviewReport"];
            inventory: components["schemas"]["InventoryItem"][];
            pack: components["schemas"]["EuAiActPack"];
        };
        /** @enum {string} */
        EuAiActPack: "eu_ai_act";
        /** @description An offer past its expiry discloses no offer content. */
        ExpiredOfferState: {
            /** @description Always true. */
            expired: boolean;
            /** Format: date-time */
            expires_at: string;
            language: string;
            notice: components["schemas"]["OfferStateNotice"];
            organization_name: string;
        };
        /** @enum {string} */
        ExplanationDimension: "skill_relevance" | "experience_relevance";
        /** @enum {string} */
        ExplanationEvidence: "verified" | "relocated" | "unverified" | "none";
        /**
         * @description One statement about one criterion. A citation says where its quote was found in the resume,
         *     never that the quote supports the statement.
         */
        ExplanationItem: {
            citation: null | components["schemas"]["Citation"];
            /** Format: uuid */
            criterion_id: string;
            dimension: components["schemas"]["ExplanationDimension"];
            evidence: components["schemas"]["ExplanationEvidence"];
            polarity: components["schemas"]["ExplanationPolarity"];
            /** @description Masked for a viewer who does not see candidate PII. */
            statement: string | null;
        };
        /** @enum {string} */
        ExplanationPolarity: "supporting" | "contradicting" | "missing" | "unverified";
        /** @enum {string} */
        ExplanationStatus: "pending" | "succeeded" | "failed";
        ExportAnswer: {
            /** @description `yes` or `no`. */
            answer: string;
            question: string;
        };
        ExportApplication: {
            job_title: string;
            stage_history: components["schemas"]["ExportStageTransition"][];
        };
        ExportCandidate: {
            /** Format: uuid */
            business_unit_id: string;
            country_code?: string | null;
            /** Format: date-time */
            created_at: string;
            /** @description `null` for a candidate who holds no email. */
            email?: string | null;
            full_name: string;
            /** Format: uuid */
            id: string;
            /** Format: date-time */
            last_activity_at: string;
            /** @description The canonical profile URL, or `null`. */
            linkedin_url?: string | null;
            locale: string;
            phone?: string | null;
            postal_code?: string | null;
            /** Format: date-time */
            retention_until: string;
            tax_id?: null | components["schemas"]["ExportTaxId"];
        };
        ExportConsent: {
            action: string;
            evidence_message_id?: string | null;
            /** Format: date-time */
            expires_at?: string | null;
            /** Format: uuid */
            id: string;
            notice: components["schemas"]["ExportNoticeIdentity"];
            /** Format: date-time */
            occurred_at: string;
            purpose: string;
            source: string;
        };
        ExportEvaluation: {
            /** Format: uuid */
            consent_id: string;
            feature: string;
            /** Format: uuid */
            id: string;
            model: string;
            /** Format: date-time */
            occurred_at: string;
            /** @description The evaluation payload while it exists. Its shape depends on the feature. */
            outcome?: unknown;
            prompt_version: string;
            provider: string;
            purpose: string;
            weights: components["schemas"]["WeightsBody"];
        };
        ExportFile: {
            /** Format: date-time */
            expires_at: string;
            kind: string;
            /** Format: int64 */
            size_bytes: number;
            /**
             * Format: date-time
             * @description Null for a file no application submission sent.
             */
            submission_confirmed_at: string | null;
            /** @description Signed URL valid for one hour. */
            url: string;
        };
        ExportFitCriterion: {
            best_recent_skill: string | null;
            /** @description Null when the profile has no skill. */
            best_skill: string | null;
            /** Format: uuid */
            criterion_id: string;
            /** Format: int32 */
            months_since_used: number | null;
            name: string | null;
            /** Format: int32 */
            recency_factor: number;
            /** Format: int32 */
            similarity: number;
        };
        /** @description The stored match score of one application. Similarities and factors are per mille. */
        ExportFitEvaluation: {
            /** Format: uuid */
            application_id: string;
            criteria: components["schemas"]["ExportFitCriterion"][];
            /** Format: date-time */
            evaluated_at: string;
            /** Format: uuid */
            job_id: string;
            /** Format: int32 */
            overall_skill_sim: number;
            /** Format: int32 */
            recent_skill_sim: number;
            /** Format: int32 */
            score_100: number;
            /**
             * Format: int32
             * @description Null when the job has no seniority level.
             */
            seniority_fit: number | null;
            tier: components["schemas"]["FitTierName"];
        };
        /** @description The stored explanation of one application's match score. */
        ExportFitExplanation: {
            /** Format: uuid */
            application_id: string;
            /**
             * Format: int32
             * @description Claimed quotes that were not found in their source.
             */
            downgraded_count: number;
            /** Format: date-time */
            generated_at: string;
            items: components["schemas"]["ExplanationItem"][];
        };
        /** @description One mailed-in message stored for the candidate. */
        ExportInboundEmail: {
            /** @description Whether this message created the candidate. */
            candidate_created: boolean;
            /** Format: date-time */
            created_at: string;
            document_ids: string[];
            /** Format: uuid */
            id: string;
            /**
             * Format: uuid
             * @description The job the message's address was for.
             */
            job_id: string | null;
            sender_authentication: null | components["schemas"]["SenderAuthentication"];
        };
        ExportMetadata: {
            /** Format: int32 */
            format_version: number;
            /** Format: date-time */
            generated_at: string;
            notes: string[];
            period: components["schemas"]["ExportPeriod"];
        };
        ExportNoticeIdentity: {
            locale: string;
            pack: string;
            sha256: string;
            /** Format: int32 */
            version: number;
        };
        ExportOffer: {
            letter: string | null;
            /** Format: date-time */
            sent_at: string | null;
            /** @description The terms as they were submitted for approval. */
            terms: unknown;
        };
        /**
         * @description `partial` when an offer sent to an earlier contact is withheld.
         * @enum {string}
         */
        ExportOffersStatus: "complete" | "partial";
        ExportOmission: {
            /** Format: int64 */
            count: number;
            /** @description `confirmed_under_previous_address`. */
            reason: string;
            /**
             * @description `application_submissions`, `candidate_documents`, `resume_parses`,
             *     `application_fit_evaluations`, `ai_audit_entries` or `privacy_requests`.
             */
            section: string;
        };
        ExportPeriod: {
            /** Format: uuid */
            business_unit_id: string | null;
            /** Format: date-time */
            from: string;
            /** Format: date-time */
            to: string;
        };
        ExportRequest: {
            /** Format: uuid */
            ai_audit_entry_id?: string | null;
            /** Format: date-time */
            completed_at?: string | null;
            /** Format: date-time */
            created_at: string;
            /** Format: date-time */
            due_at: string;
            /** Format: date-time */
            execute_after?: string | null;
            has_response: boolean;
            /** Format: uuid */
            id: string;
            kind: string;
            message?: string | null;
            requested_by: string;
            resolution?: string | null;
            status: string;
        };
        /** @description One reading of a resume the candidate's record holds. */
        ExportResumeParse: {
            /** Format: int32 */
            hidden_text_removed: number;
            profile: null | components["schemas"]["ParsedProfile"];
            /** Format: date */
            received_on: string;
            /** @description `pending`, `awaiting_consent`, `succeeded`, or `failed`. */
            status: string;
            warnings: components["schemas"]["ResumeWarning"][];
        };
        /**
         * @description One screening session. An unverified recipient's entry has no `ai_review`, `questions`, or
         *     `messages`.
         */
        ExportScreening: {
            ai_review?: string;
            channel: string;
            /** Format: date-time */
            ended_at: string | null;
            job_title: string;
            messages?: components["schemas"]["ExportScreeningMessage"][];
            questions?: components["schemas"]["ScreeningQuestionBody"][];
            recipient_unverified: boolean;
            /** Format: date-time */
            started_at: string;
            status: string;
        };
        ExportScreeningMessage: {
            /** Format: date-time */
            at: string;
            body: string | null;
            content_kind: string;
            direction: string;
            role: string;
            /** @description An SMS sender is not authenticated by the channel. */
            sender_unverified: boolean;
            /** @description The provider template sent in place of a text. */
            template: unknown;
            /** Format: int32 */
            turn: number;
        };
        ExportStageTransition: {
            /** @description Null on the initial transition, which has no source stage. */
            from_stage: string | null;
            /** Format: date-time */
            moved_at: string;
            to_stage: string;
        };
        /** @description One application the candidate sent through a public form and confirmed. */
        ExportSubmission: {
            answers: components["schemas"]["ExportAnswer"][];
            /** Format: date-time */
            confirmed_at: string;
            /** @description `email_link` or `phone_code`. */
            confirmed_via: string;
            /** Format: date-time */
            created_at: string;
            job_title: string;
            privacy_notice: components["schemas"]["ExportNoticeIdentity"];
            /** @description Purposes the person ticked on the form and the confirmation granted. */
            purposes: string[];
            reference: string;
            submitted_contact: components["schemas"]["ExportSubmittedContact"];
        };
        ExportSubmittedContact: {
            country_code?: string | null;
            email?: string | null;
            full_name: string;
            linkedin_url?: string | null;
            phone?: string | null;
        };
        /** @description The candidate's job preferences, and whether they are in the talent pool. */
        ExportTalentPool: {
            desired_contract_types: string[];
            desired_pay: null | components["schemas"]["DesiredPay"];
            /** @description Both consents that the pool needs are active. */
            in_talent_pool: boolean;
        };
        ExportTaxId: {
            /** @description The kind of the country pack, such as `cpf`. */
            kind: string;
            /** @description Always `true`: the value is never stored. */
            on_file: boolean;
        };
        /** @description A submitted scorecard in the candidate's export, without interviewer identity. */
        ExportedSubmission: {
            /** Format: uuid */
            application_id: string;
            job_title: string;
            notes: string | null;
            ratings: components["schemas"]["ScorecardRating"][];
            recommendation: components["schemas"]["ScorecardRecommendation"];
            stage: string;
            /** Format: uuid */
            stage_id: string;
            /** Format: date-time */
            submitted_at: string;
        };
        /** @description One invalid field in a `validation-failed` response. */
        FieldError: {
            /**
             * @description A stable code the frontend translates, such as `tax_id.invalid_checksum`. Absent when the
             *     error has none.
             */
            code?: string;
            /**
             * Format: int32
             * @description UTF-16 code unit offset just past the refused part.
             */
            end?: number;
            /** @description The kind of identity key that the part reads as. */
            key_kind?: components["schemas"]["TalentKeyKind"];
            /** @description `en-US`, safe to show to an end user. Never echoes the submitted value. */
            message: string;
            /** @description JSON Pointer (RFC 6901) to the field in the request body. `""` is the whole body. */
            pointer: string;
            /** @description The guardrail rule that the part breaks. */
            rule_id?: string;
            /**
             * Format: int32
             * @description UTF-16 code unit offset in the submitted text where the refused part starts. Absent, as
             *     are the members below, unless the error locates a part of a text. The text itself is
             *     never returned.
             */
            start?: number;
        };
        /**
         * Format: binary
         * @description The file's bytes.
         */
        FileContent: string;
        /** @description One rule of the legal guardrail that the job breaks. */
        FindingBody: {
            category: components["schemas"]["RuleCategoryName"];
            /** @description `compliance.<rule_id>`: the code a `job-not-ready` problem names for this finding. */
            code: string;
            /**
             * Format: int32
             * @description UTF-16 code unit offset just past the match. Absent for pay and location findings.
             */
            end?: number;
            /** @description The matched text of the field. Absent for pay and location findings. */
            excerpt?: string;
            /** @description The law the rule follows, such as `ADEA, 29 U.S.C. § 623(e)`. */
            legal_reference: string;
            /**
             * @description The JSON pointer of the field, such as `/requirements_json/criteria/2/name`. Pay findings
             *     name `/salary_min_cents`, location findings `/location_subdivision_code`.
             */
            pointer: string;
            /** @description Stable, such as `us.citizenship.requirement`. */
            rule_id: string;
            severity: components["schemas"]["SeverityName"];
            /**
             * Format: int32
             * @description UTF-16 code unit offset of the match in the field. Absent for pay and location findings.
             */
            start?: number;
        };
        FitCriterion: {
            best_recent_skill: string | null;
            /** @description Masked for a viewer who does not see candidate PII. */
            best_skill: string | null;
            /** Format: uuid */
            criterion_id: string;
            /** Format: int32 */
            months_since_used: number | null;
            must_have: boolean;
            name: string;
            /**
             * Format: int32
             * @description Per mille.
             */
            recency_factor: number;
            /**
             * Format: int32
             * @description Per mille.
             */
            similarity: number;
            /** Format: int32 */
            weight: number;
        };
        /** @description Every member an evaluation adds to the summary is null, or empty, unless it is scored. */
        FitEvaluation: components["schemas"]["FitSummary"] & {
            /** Format: uuid */
            ai_audit_entry_id: string | null;
            criteria: components["schemas"]["FitCriterion"][];
            distance: null | components["schemas"]["Distance"];
            /** Format: date-time */
            evaluated_at: string | null;
            explanation: null | components["schemas"]["FitExplanation"];
            /** Format: int32 */
            fit_raw: number | null;
            /** Format: uuid */
            resume_parse_id: string | null;
            settings: null | components["schemas"]["MatchSettings"];
            subscores: null | components["schemas"]["FitSubscores"];
        };
        FitExplanation: {
            /** Format: int32 */
            downgraded_count: number;
            /** Format: date-time */
            generated_at: string | null;
            items: components["schemas"]["ExplanationItem"][];
            model: string | null;
            provider: string | null;
            status: components["schemas"]["ExplanationStatus"];
        };
        /** @enum {string} */
        FitReason: "no_consent" | "no_resume" | "parse_pending" | "parse_failed" | "no_criteria" | "no_active_component" | "stale" | "ai_not_configured" | "capability_unsupported" | "evaluation_failed";
        /** @enum {string} */
        FitStatus: "scored" | "pending" | "not_scored";
        FitSubscores: {
            /**
             * Format: int32
             * @description Per mille.
             */
            overall_skill_sim: number;
            /** Format: int32 */
            recent_skill_sim: number;
            /**
             * Format: int32
             * @description Null when the job has no seniority level.
             */
            seniority_fit: number | null;
        };
        FitSummary: {
            reason: null | components["schemas"]["FitReason"];
            /** @description A decimal from 0.0 to 5.0, for example `3.5`. */
            score: string | null;
            /** Format: int32 */
            score_100: number | null;
            status: components["schemas"]["FitStatus"];
            tier: null | components["schemas"]["FitTierName"];
        };
        /** @enum {string} */
        FitTierName: "high" | "medium" | "low";
        /** @description One bar of a funnel. */
        FunnelBar: {
            /** @description The default stage key, or the stage's ID for a custom stage of a job funnel. */
            key: string;
            /** @description The stage's custom name, in a job funnel. */
            label?: string | null;
            passthrough_rate?: null | components["schemas"]["Decimal2"];
            /** Format: int64 */
            reached: number;
            /**
             * Format: uuid
             * @description Present in a job funnel.
             */
            stage_id?: string | null;
        };
        /** @description A gate decision proposal of the signed-in person. */
        GateProposalBody: {
            /** Format: uuid */
            business_unit_id: string;
            /** @description Untrusted text: render it as plain text. */
            comment?: string | null;
            /** @description `approve` or `reject`. */
            decision: string;
            /** Format: date-time */
            expires_at: string;
            /** @description `job_approval`. */
            gate: string;
            /** Format: uuid */
            id: string;
            /** @description `pending`, `confirmed`, `superseded`, `expired`, or `cancelled`. */
            status: string;
            /**
             * Format: uuid
             * @description The job, for `job_approval`.
             */
            subject_id: string;
            /** @description `tlv_<key_id>` of the MCP key that proposed it; `null` for a playground call. */
            via_key_prefix?: string | null;
        };
        GateProposalList: {
            /** @description Newest first. */
            items: components["schemas"]["GateProposalBody"][];
            /** @description Pass it as `cursor` for the next page; `null` on the last page. */
            next_cursor?: string | null;
        };
        GenerateCareerSiteRevision: {
            language: components["schemas"]["JobLanguageName"];
            /** Format: uuid */
            parent_revision_id?: string | null;
            prompt: string;
        };
        /** @description How one AI Job Architect call was answered. */
        GenerationBody: {
            model: string;
            /** @description The prompt version that produced the proposal. */
            prompt_version: string;
            /** @description The provider kind name, such as `fake` or `openai-compatible`. */
            provider: string;
            /** Format: uuid */
            usage_record_id: string;
        };
        /** @description How many openings the job has, by status. */
        HeadcountBody: {
            /** Format: int32 */
            cancelled: number;
            /** Format: int32 */
            filled: number;
            /** Format: int32 */
            open: number;
            /**
             * Format: int32
             * @description Every opening, whatever its status.
             */
            total: number;
        };
        /**
         * @description The closed list of constructs the hidden text rules do not judge.
         * @enum {string}
         */
        HiddenTextLimitCode: "multi_shape_cover" | "composite_clip" | "non_uniform_background" | "soft_mask" | "group_alpha" | "blend_mode" | "annotation_over_text" | "empty_glyph" | "type3_no_paint" | "unverified_encoding" | "picture_background" | "vml_shape" | "embedded_font" | "unplaced_line" | "photo" | "unread_construct";
        HumanReviewReport: {
            /** Format: int64 */
            evaluations: number;
            outcomes: components["schemas"]["ReviewOutcome"][];
            /** Format: int32 */
            share_basis_points: number;
            /** Format: int64 */
            with_review_request: number;
        };
        /** @description The identity statement of a user who released a waiting request. */
        IdentityCheck: {
            /** @description Must be `true`: the user checked the person's identity. */
            identity_checked: boolean;
            /** @description `true` when the user also checked that the person holds the candidate's current phone. */
            phone_checked?: boolean;
            /**
             * Format: int32
             * @description The `phone_revision` the user saw; required with `phone_checked`.
             */
            phone_revision?: number | null;
            /** @description How the person was checked: `in_person`, `phone_call`, `letter`, or `other` (default). */
            received_via?: string | null;
        };
        InboundEmailResult: {
            /** Format: uuid */
            candidate_id: string;
            created: boolean;
            document_ids: string[];
            /** Format: uuid */
            job_id: string | null;
            review_status: components["schemas"]["ResumeDocumentReviewStatus"];
        };
        /** @enum {string} */
        IntakeDropKind: "limit" | "cap" | "expired";
        IntakeKnockout: {
            answers: components["schemas"]["IntakeKnockoutAnswer"][];
            flagged: boolean;
        };
        IntakeKnockoutAnswer: {
            answer: components["schemas"]["KnockoutAnswerValue"];
            disqualifying: boolean;
            question: string;
            /** Format: uuid */
            question_id: string;
        };
        IntakePrivacyNotice: {
            locale: components["schemas"]["JobLanguageName"];
            pack: string;
            sha256: string;
            /** Format: int32 */
            version: number;
        };
        /** @description A key the viewer does not see unmasked is null. */
        IntakeSubmittedContact: {
            country_code: string | null;
            email: string | null;
            full_name: string;
            linkedin_url: string | null;
            phone: string | null;
        };
        InventoryItem: {
            /** Format: int64 */
            evaluations: number;
            feature: string;
            /** Format: date-time */
            first_used: string;
            /** Format: date-time */
            last_used: string;
            llm_purpose: string;
            model: string;
            prompt_version: string;
            provider: string;
        };
        /** @description An invitation to join the caller's organization. Never the token. */
        InvitationBody: {
            /** Format: date-time */
            created_at: string;
            email: string;
            /** @description The link has expired; resending it gives a new one. */
            expired: boolean;
            /** Format: date-time */
            expires_at: string;
            /** Format: uuid */
            id: string;
            /**
             * Format: uuid
             * @description The user who sent it.
             */
            invited_by: string;
            /** @description The memberships the person gets on acceptance; empty for owners and admins. */
            memberships: components["schemas"]["MembershipBody"][];
            org_role: components["schemas"]["OrgRoleName"];
            /**
             * Format: date-time
             * @description When the current link was sent.
             */
            sent_at: string;
        };
        /** @description Pending invitations. */
        InvitationList: {
            /** @description Newest first. Expired ones are included, marked `expired`. */
            invitations: components["schemas"]["InvitationBody"][];
        };
        /** @description An invitation token, from the link's fragment. */
        InvitationLookup: {
            token: string;
        };
        /** @description What an invitation link is for. */
        InvitationPreviewBody: {
            email: string;
            organization_name: string;
            organization_slug: string;
        };
        /** @description A job. */
        JobBody: {
            /** @description `off`: autopilot takes no action on this job. */
            autopilot_mode: string;
            /** Format: uuid */
            business_unit_id: string;
            /** Format: date-time */
            closed_at?: string | null;
            /**
             * @description The legal guardrail's findings on the current content (`GET
             *     /v1/countries/{country_code}/job-profile` names the rule set).
             */
            compliance: components["schemas"]["ComplianceBody"];
            /**
             * @description A contract type ID of the location country's pack (`GET
             *     /v1/countries/{country_code}/job-profile`).
             */
            contract_type?: string | null;
            /** Format: date-time */
            created_at: string;
            created_by: components["schemas"]["CreatedByBody"];
            department?: string | null;
            /**
             * @description Plain text: blank lines separate paragraphs, and lines starting with `- ` are list items.
             *     Never HTML.
             */
            description: string;
            /** Format: date-time */
            filled_at?: string | null;
            headcount: components["schemas"]["HeadcountBody"];
            /** Format: uuid */
            id: string;
            knockout_questions: components["schemas"]["KnockoutQuestionBody"][];
            language: components["schemas"]["JobLanguageName"];
            location: components["schemas"]["JobLocationBody"];
            /**
             * Format: date-time
             * @description The latest approval.
             */
            opened_at?: string | null;
            /** @description In creation order. */
            openings: components["schemas"]["OpeningBody"][];
            pending_approval?: null | components["schemas"]["PendingApprovalBody"];
            requirements_json: components["schemas"]["RequirementsBody"];
            salary?: null | components["schemas"]["SalaryBody"];
            scorecard_template: components["schemas"]["ScorecardTemplateBody"];
            status: components["schemas"]["JobStatusName"];
            title: string;
            /** Format: date-time */
            updated_at: string;
            workplace_type: components["schemas"]["WorkplaceTypeName"];
        };
        JobIntakeDrop: {
            /** Format: int64 */
            dropped_count: number;
            /** Format: date-time */
            last_dropped_at: string;
            reason: components["schemas"]["IntakeDropKind"];
        };
        JobIntakeDrops: {
            /** Format: date-time */
            confirmation_email_ceiling_reached_at: string | null;
            items: components["schemas"]["JobIntakeDrop"][];
        };
        /**
         * @description The language of the job's content.
         * @enum {string}
         */
        JobLanguageName: "en-US" | "pt-BR";
        /** @description A page of a business unit's jobs. */
        JobList: {
            /** @description Newest first. */
            items: components["schemas"]["JobBody"][];
            /** @description Pass it as `cursor` for the next page; `null` on the last page. */
            next_cursor?: string | null;
        };
        /** @description Where the person will work, as staff read it: with the postal code distances are measured to. */
        JobLocationBody: components["schemas"]["LocationBody"] & {
            /** @description In the form of the country's pack; `null` when not given. */
            postal_code?: string | null;
        };
        /** @description The stored settings with what "How this score works" shows. */
        JobMatchSettings: {
            candidate_explanation_visible: boolean;
            /** Format: int32 */
            recency_window_months: number;
            seniority_level: null | components["schemas"]["MatchSeniorityLevel"];
            seniority_levels: components["schemas"]["SeniorityLevelYears"][];
            similarity: components["schemas"]["SimilarityBounds"];
            /**
             * Format: int32
             * @description Grows with each change of the weights, the window or the level.
             */
            version: number;
            weights: components["schemas"]["MatchWeightsBody"];
        };
        JobPreferences: {
            contract_types: string[];
            desired_pay: null | components["schemas"]["DesiredPay"];
        };
        JobRanking: {
            items: components["schemas"]["RankedApplication"][];
            next_cursor: string | null;
            not_scored: components["schemas"]["UnscoredApplication"][];
            not_scored_next_cursor: string | null;
            /** Format: int64 */
            pending_count: number;
            preview: boolean;
            settings: components["schemas"]["MatchSettings"];
        };
        /**
         * @description A job's status: `draft` until it is submitted for approval.
         * @enum {string}
         */
        JobStatusName: "draft" | "pending_approval" | "open" | "closed" | "filled";
        JsonRpcError: {
            /** Format: int64 */
            code: number;
            data?: Record<string, never> | null;
            message: string;
        };
        /** @description A JSON-RPC 2.0 message from the client. */
        JsonRpcMessage: {
            /** @description A string of at most 128 characters or a 64-bit integer; absent on a notification. */
            id?: Record<string, never> | null;
            /** @description `2.0`. */
            jsonrpc: string;
            /** @description Absent on a response of the client. */
            method?: string | null;
            params?: Record<string, never> | null;
        };
        /** @description A JSON-RPC 2.0 response: `result` or `error`, never both. */
        JsonRpcResponse: {
            error?: null | components["schemas"]["JsonRpcError"];
            id?: Record<string, never> | null;
            jsonrpc: string;
            result?: Record<string, never> | null;
        };
        /** @description One key of a write that another candidate holds (ADR 0010 section 3). */
        KeyConflict: {
            /**
             * Format: uuid
             * @description The candidate that holds the key.
             */
            candidate_id: string;
            /** @description `email`, `phone`, `tax_id` or `linkedin_url`. */
            key: string;
        };
        /** @enum {string} */
        KnockoutAnswerValue: "yes" | "no";
        /** @description A yes-or-no question asked when a candidate applies. */
        KnockoutQuestionBody: {
            disqualifying_answer: components["schemas"]["DisqualifyingAnswerName"];
            /** Format: uuid */
            id: string;
            question: string;
        };
        /** @description A knockout question as a request gives it. */
        KnockoutQuestionRequest: {
            disqualifying_answer: components["schemas"]["DisqualifyingAnswerName"];
            /**
             * Format: uuid
             * @description Assigned when missing.
             */
            id?: string | null;
            /** @description 1 to 300 characters after trimming. */
            question: string;
        };
        /** @description One lane's sends of the day against its allowance. */
        LaneUsage: {
            /** Format: int64 */
            allowance: number;
            /** Format: int64 */
            sent: number;
        };
        /** @description The verified fields of the organization's license. */
        License: {
            /** @description The modules of the license that this version knows. */
            enabled_modules: components["schemas"]["EnterpriseModule"][];
            /** Format: date-time */
            expires_at: string;
            /** @description The license is valid and expires within 30 days. */
            expires_soon: boolean;
            /** Format: date-time */
            issued_at: string;
            /** Format: uuid */
            license_id: string;
            licensee: string;
            /** Format: int64 */
            max_seats: number;
            test_license: boolean;
            tier: string;
            /** @description The module names this version does not know, sorted. */
            unsupported_modules: string[];
        };
        /** @enum {string} */
        LicenseStateName: "community_build" | "absent" | "valid" | "expired";
        LicenseStatus: {
            /** @description The modules allowed now; empty unless `state` is `valid`. */
            active_modules: components["schemas"]["EnterpriseModule"][];
            /** @description The edition of the server. */
            build: components["schemas"]["EditionName"];
            /** @description The effective edition of the caller's organization. */
            edition: components["schemas"]["EditionName"];
            license?: null | components["schemas"]["License"];
            over_seat_limit: boolean;
            rejected_keys: components["schemas"]["RejectedLicenseKey"][];
            /**
             * Format: int64
             * @description The organization's active users.
             */
            seats_used: number;
            state: components["schemas"]["LicenseStateName"];
        };
        /** @description An application with a live offer, in a refused bulk move. */
        LiveOfferApplication: {
            /** Format: uuid */
            application_id: string;
            /** Format: uuid */
            offer_id: string;
        };
        /** @enum {string} */
        LiveStatus: "ok";
        /** @description The `/healthz` body. */
        Liveness: {
            status: components["schemas"]["LiveStatus"];
        };
        /** @description The organization's LLM provider configuration. Never the key. */
        LlmCredentials: {
            /** @description Whether a key is stored. The key itself is never returned. */
            api_key_set: boolean;
            /** @description `null` for the provider's default endpoint. */
            base_url?: string | null;
            /** @description `null` when the organization has no embedding model. */
            embedding_model?: string | null;
            model: string;
            provider: components["schemas"]["LlmProviderName"];
            /** Format: date-time */
            updated_at: string;
            /**
             * Format: uuid
             * @description The user who saved it.
             */
            updated_by: string;
            /** @description Opaque. Send it back as `expected_version` to save over this state only. */
            version: string;
        };
        /**
         * @description An LLM provider an organization can use.
         * @enum {string}
         */
        LlmProviderName: "openai-compatible" | "anthropic" | "gemini" | "ollama";
        /** @description Where the person will work. */
        LocationBody: {
            city?: string | null;
            /** @description ISO 3166-1 alpha-2: the country of employment, which selects the job's Country Pack. */
            country_code: string;
            /** @description ISO 3166-2, such as `US-CO`. */
            subdivision_code?: string | null;
        };
        MatchJustification: {
            distance: null | components["schemas"]["TalentDistance"];
            /** Format: int32 */
            experience_years: number;
            /** @description The members withheld from the caller. */
            masked_fields: string[];
            /** @description Null when withheld from the caller. */
            matched_skills: components["schemas"]["TalentMatchedSkill"][] | null;
            preferences: null | components["schemas"]["TalentPreferences"];
            semantic: null | components["schemas"]["TalentSemanticMatch"];
            text: null | components["schemas"]["TalentTextMatch"];
        };
        /** @enum {string} */
        MatchSeniorityLevel: "entry" | "junior" | "mid" | "senior" | "lead";
        MatchSettings: {
            /**
             * @description Whether candidates see their AI evaluation. A write that leaves it out, or sends null,
             *     keeps the stored value. The ranking does not send it.
             */
            candidate_explanation_visible?: boolean | null;
            /** Format: int32 */
            recency_window_months: number;
            seniority_level: null | components["schemas"]["MatchSeniorityLevel"];
            weights: components["schemas"]["MatchWeightsBody"];
        };
        /** @description A save of the settings: `MatchSettings`, and the version of the form it was made from. */
        MatchSettingsUpdate: {
            /**
             * @description Whether candidates see their AI evaluation. A write that leaves it out, or sends null,
             *     keeps the stored value.
             */
            candidate_explanation_visible?: boolean | null;
            /**
             * Format: int32
             * @description The `version` that was read. When it is no longer the stored one and the write would change
             *     the scoring settings, it is refused. Left out or null, the write replaces what is stored.
             */
            expected_version?: number | null;
            /** Format: int32 */
            recency_window_months: number;
            seniority_level: null | components["schemas"]["MatchSeniorityLevel"];
            weights: components["schemas"]["MatchWeightsBody"];
        };
        /** @description Integers from 0 to 100 that sum to 100. */
        MatchWeightsBody: {
            /** Format: int32 */
            overall_skill: number;
            /** Format: int32 */
            recent_skill: number;
            /** Format: int32 */
            seniority: number;
        };
        /** @description An MCP key of the signed-in user. */
        McpKeyBody: {
            /** Format: date-time */
            created_at: string;
            display_prefix: string;
            /** Format: date-time */
            expires_at: string;
            /** Format: uuid */
            id: string;
            /**
             * Format: date-time
             * @description Recorded at most once per minute; `null` until the key is first used.
             */
            last_used_at?: string | null;
            name: string;
            /**
             * Format: date-time
             * @description `null` until the key is revoked.
             */
            revoked_at?: string | null;
        };
        McpKeyList: {
            /** @description Newest first, revoked and expired keys included. */
            items: components["schemas"]["McpKeyBody"][];
        };
        /** @description The user an MCP key acts as. */
        McpKeyUser: {
            display_name: string;
            /** Format: uuid */
            id: string;
        };
        /**
         * @description The caller (the signed-in user, or the API key), their organization, the business units
         *     they can read, and their permissions.
         */
        Me: {
            /** @description The API key of a request authenticated with one; absent for a signed-in user. */
            api_key?: components["schemas"]["MeApiKey"];
            business_units: components["schemas"]["MeBusinessUnit"][];
            edition: components["schemas"]["EditionName"];
            /**
             * @description The Enterprise modules the organization's license allows now; empty in the Community
             *     Edition.
             */
            enterprise_modules: components["schemas"]["EnterpriseModule"][];
            organization: components["schemas"]["MeOrganization"];
            permissions: components["schemas"]["MePermissions"];
            user?: null | components["schemas"]["MeUser"];
        };
        /** @description The API key a request authenticated with. */
        MeApiKey: {
            /** @description `tlv_<key_id>`: identifies the key and cannot authenticate. */
            display_prefix: string;
            grant: components["schemas"]["ApiKeyGrantBody"];
            /** Format: uuid */
            id: string;
            name: string;
        };
        /** @description A business unit the signed-in user can read. */
        MeBusinessUnit: {
            archived: boolean;
            /** @description ISO 3166-1 alpha-2. */
            country_code: string;
            /** @description ISO 4217. */
            currency_code: string;
            distance_unit: components["schemas"]["DistanceUnitName"];
            /** Format: uuid */
            id: string;
            is_external_client: boolean;
            name: string;
            role?: null | components["schemas"]["BusinessUnitRoleName"];
        };
        /** @description The signed-in user's organization. */
        MeOrganization: {
            /** Format: uuid */
            id: string;
            name: string;
            slug: string;
        };
        /** @description The signed-in user's permissions. */
        MePermissions: {
            /** @description Permissions per business unit ID, such as `jobs.read`. */
            business_units: {
                [key: string]: string[];
            };
            /** @description Organization-wide permissions, such as `organization.read`. */
            organization: string[];
        };
        /** @description The signed-in user. */
        MeUser: {
            display_name: string;
            email: string;
            /** Format: uuid */
            id: string;
            org_role: components["schemas"]["OrgRoleName"];
        };
        /**
         * @description What the numbers of a widget count.
         * @enum {string}
         */
        MeasureUnit: "count" | "percent" | "days" | "hours";
        /**
         * @description How a person can act in one business unit.
         * @enum {string}
         */
        MemberAccess: "organization" | "recruiter" | "hiring_manager" | "interviewer" | "client_reviewer";
        /** @description A person who can act in the business unit. */
        MemberBody: {
            access: components["schemas"]["MemberAccess"];
            /** @description `null` when masked for the caller (listed in `masked_fields`). */
            display_name?: string | null;
            /** @description `null` when masked for the caller (listed in `masked_fields`). */
            email?: string | null;
            /**
             * @description The fields masked for the caller, written as `null`. Always empty in the Community
             *     Edition; in the Enterprise Edition a `client_reviewer` of an external-client unit gets
             *     `email` here and a `display_name` shortened to the given name and the last name's
             *     initial.
             */
            masked_fields: string[];
            /** Format: uuid */
            user_id: string;
        };
        /** @description The member directory of one business unit. */
        MemberList: {
            /** @description By name. */
            members: components["schemas"]["MemberBody"][];
        };
        /** @description One business unit role in one unit. */
        MembershipBody: {
            /** Format: uuid */
            business_unit_id: string;
            /**
             * @description `client_reviewer` is Enterprise only, and only in an external-client unit, where the
             *     Enterprise build masks the PII it reads.
             */
            role: components["schemas"]["BusinessUnitRoleName"];
        };
        /** @description A channel account. Never a secret. */
        MessagingAccount: {
            /** @description `whatsapp_cloud` or `twilio`. */
            adapter: string;
            /** Format: date-time */
            created_at: string;
            display_name: string;
            /** @description Always `true`: the access token (WhatsApp) or auth token (SMS) is required. */
            has_access_secret: boolean;
            /** @description Whether a webhook secret is stored: `true` for `whatsapp`, `false` for `sms`. */
            has_webhook_secret: boolean;
            /** Format: uuid */
            id: string;
            kind: components["schemas"]["MessagingAccountKind"];
            /** @description WhatsApp: the WhatsApp Business Account ID. SMS: the Twilio account SID. */
            provider_account_id: string;
            /** @description WhatsApp: the Cloud API phone number ID. SMS: the sending number in E.164. */
            sender_id: string;
            status: components["schemas"]["MessagingAccountStatus"];
            templates: components["schemas"]["MessagingTemplates"];
            /** Format: date-time */
            updated_at: string;
            /**
             * @description Where the provider sends webhooks: `PUBLIC_ORIGIN` and
             *     `/v1/webhooks/messaging/{adapter}/{id}`; the path alone when the server has no
             *     `PUBLIC_ORIGIN`.
             */
            webhook_url: string;
        };
        /**
         * @description The kind of channel an account serves. The email channel needs no account.
         * @enum {string}
         */
        MessagingAccountKind: "whatsapp" | "sms";
        /** @description The organization's accounts. */
        MessagingAccountList: {
            items: components["schemas"]["MessagingAccount"][];
        };
        /**
         * @description Whether an account sends.
         * @enum {string}
         */
        MessagingAccountStatus: "active" | "disabled";
        /** @description The provider's language code of a template, for each locale. */
        MessagingTemplateLanguages: {
            /** @description Such as `en_US`. */
            "en-US": string;
            /** @description Such as `pt_BR`. */
            "pt-BR": string;
        };
        /** @description The approved template of one purpose at the provider, per locale. */
        MessagingTemplateSet: {
            languages: components["schemas"]["MessagingTemplateLanguages"];
            /** @description The template's name at the provider: lowercase letters, digits, and underscores. */
            name: string;
        };
        /**
         * @description A WhatsApp account's approved templates: `opening` carries the pack's opening text and two
         *     quick-reply buttons, `1` and `2`; `resume` reopens a closed 24-hour window. `{}` for an
         *     account without any, and always for `sms`.
         */
        MessagingTemplates: {
            opening?: components["schemas"]["MessagingTemplateSet"];
            resume?: components["schemas"]["MessagingTemplateSet"];
        };
        /** @description One value: a count is an integer; a rate or a duration is a string with two decimals, or `null` when its denominator is zero; `text` is a key such as a job's status. */
        MetricValue: number | string | null;
        MovePipelineApplication: {
            /**
             * Format: int64
             * @description The application's `revision` as the caller read it.
             */
            expected_revision: number;
            /** Format: uuid */
            from_stage_id: string;
            /** Format: uuid */
            to_stage_id: string;
        };
        MovePipelineApplications: {
            items: components["schemas"]["BulkStageMoveItem"][];
            /** Format: uuid */
            to_stage_id: string;
        };
        NaturalSearchRequest: {
            /**
             * Format: int32
             * @description 25 when absent.
             */
            limit?: number;
            query: string;
        };
        NaturalSearchResult: {
            interpretation: components["schemas"]["SearchInterpretation"];
            result: components["schemas"]["TalentSearchResult"];
        };
        /** @description A notice in the candidate's locale. */
        NoticeBody: {
            /** @description SHA-256 of the notice template, 64 lowercase hex digits. A grant names it. */
            sha256: string;
            /** @description The notice, filled for this controller (Markdown). */
            text: string;
            /** Format: int32 */
            version: number;
        };
        /**
         * @description Which notice.
         * @enum {string}
         */
        NoticeKindName: "privacy" | "ai_scoring" | "interview_recording" | "talent_pool";
        /** @description The identity of one notice text. */
        NoticeLocaleHash: {
            locale: components["schemas"]["NoticeLocaleName"];
            /**
             * @description The SHA-256 of the notice template in this locale, as 64 lowercase hex characters. It is
             *     the same for every organization: placeholders are filled after hashing.
             */
            sha256: string;
        };
        /**
         * @description A locale every notice is written in.
         * @enum {string}
         */
        NoticeLocaleName: "en-US" | "pt-BR";
        /** @description The current version of one notice and the hash of its text in each locale. */
        NoticeVersion: {
            /** @description `privacy`, or the consent purpose the notice is for. */
            kind: components["schemas"]["NoticeKindName"];
            /** @description One entry per locale, `en-US` first. */
            locales: components["schemas"]["NoticeLocaleHash"][];
            /**
             * Format: int32
             * @description For a purpose notice: a consent granted for an older version is not active. `null` for
             *     the privacy notice, which no consent refers to.
             */
            min_valid_version?: number | null;
            /**
             * Format: int32
             * @description The current version.
             */
            version: number;
        };
        Offer: {
            additional_terms: string | null;
            answer: null | components["schemas"]["OfferAnswer"];
            /** Format: uuid */
            application_id: string;
            /** @description The rows of earlier revisions. */
            approvals_history: components["schemas"]["OfferApprover"][];
            /** Format: date-time */
            approved_at: string | null;
            /** @description The current revision's approvers. */
            approvers: components["schemas"]["OfferApprover"][];
            /** Format: int64 */
            base_salary_cents: number | null;
            candidate: components["schemas"]["OfferCandidate"];
            contract_type: components["schemas"]["OfferContractType"];
            /** Format: date-time */
            created_at: string;
            created_by: components["schemas"]["CreatedByBody"];
            currency: string | null;
            /** @description The candidate's emails about the offer. */
            deliveries: components["schemas"]["OfferDelivery"][];
            /** Format: date-time */
            expires_at: string | null;
            /** Format: int32 */
            expires_in_days: number;
            /** Format: uuid */
            id: string;
            /** Format: uuid */
            job_id: string;
            /** Format: uuid */
            job_opening_id: string;
            letter_body: string | null;
            letter_sha256: string | null;
            link_delivery: null | components["schemas"]["OfferLinkDelivery"];
            pay_findings: components["schemas"]["OfferPayFinding"][];
            recipient: components["schemas"]["OfferRecipient"];
            rendered_letter: string | null;
            /** Format: int32 */
            revision: number;
            salary_period: string | null;
            /** Format: date-time */
            sent_at: string | null;
            /** Format: int64 */
            sign_on_bonus_cents: number | null;
            /** Format: date */
            start_date: string | null;
            status: components["schemas"]["OfferStatus"];
            /** Format: date-time */
            submitted_at: string | null;
            submitted_by: null | components["schemas"]["Submitter"];
            /** Format: date-time */
            updated_at: string;
            /** Format: int64 */
            variable_pay_target_cents: number | null;
        };
        /** @description The candidate's answer. Null until the candidate accepts or declines. */
        OfferAnswer: {
            /** Format: date-time */
            answered_at: string;
            decline_note: string | null;
            decline_reason: string | null;
            signature_name: string | null;
            /** Format: date-time */
            signed_at: string | null;
            status: components["schemas"]["OfferStatus"];
        };
        OfferApprovalRequest: {
            comment?: string | null;
            /** @description The `recipient.tag` of the offer the approver read. */
            recipient_tag: string;
            /** Format: int32 */
            revision: number;
        };
        OfferApprover: {
            comment: string | null;
            /** Format: date-time */
            decided_at: string | null;
            decision: string | null;
            display_name: string;
            /** Format: int32 */
            revision: number;
            self_approved: boolean;
            /** Format: uuid */
            user_id: string;
        };
        OfferCandidate: {
            full_name: string | null;
            /** Format: uuid */
            id: string;
        };
        /**
         * @description What the last code request of a phone-bound offer did. Staff only.
         * @enum {string}
         */
        OfferCodeRequestOutcome: "sent" | "throttled" | "capped" | "channel_unavailable" | "ineligible";
        OfferContractType: {
            id: string;
            label: string;
        };
        /** @enum {string} */
        OfferDeclineReason: "compensation" | "accepted_other_offer" | "role_or_scope" | "location_or_remote" | "start_date" | "personal" | "other";
        /** @description One email of the candidate about an offer. */
        OfferDelivery: {
            /** Format: date-time */
            at: string;
            kind: components["schemas"]["OfferDeliveryKind"];
            skip_reason: null | components["schemas"]["OfferDeliverySkipReason"];
            status: components["schemas"]["OfferDeliveryStatus"];
        };
        /**
         * @description The kinds of email the candidate gets.
         * @enum {string}
         */
        OfferDeliveryKind: "offer_sent" | "offer_accepted_receipt" | "onboarding_invitation" | "onboarding_reupload_requested" | "onboarding_completed" | "onboarding_document_alert";
        /** @enum {string} */
        OfferDeliverySkipReason: "no_email" | "candidate_erased" | "link_superseded" | "offer_withdrawn" | "recipient_inactive" | "recipient_changed" | "shared_record" | "recipient_no_access";
        /** @enum {string} */
        OfferDeliveryStatus: "pending" | "sending" | "sent" | "skipped" | "failed";
        /**
         * @description The contact a share issues the entry credential for.
         * @enum {string}
         */
        OfferDispatchContact: "phone";
        /**
         * @description An offer's fields. Every member is optional; only `job_opening_id` is required to create.
         *     In an edit, an absent member keeps its value and `null` clears a date or an amount.
         */
        OfferFields: {
            additional_terms?: string | null;
            approver_user_ids?: string[] | null;
            /** Format: int64 */
            base_salary_cents?: number | null;
            contract_type?: string | null;
            currency?: string | null;
            /** Format: int64 */
            expires_in_days?: number | null;
            /** Format: uuid */
            job_opening_id?: string | null;
            letter_body?: string | null;
            salary_period?: string | null;
            /** Format: int64 */
            sign_on_bonus_cents?: number | null;
            /** Format: date */
            start_date?: string | null;
            /** Format: int64 */
            variable_pay_target_cents?: number | null;
        };
        /**
         * @description How the current link version reached the candidate.
         * @enum {string}
         */
        OfferLinkDelivery: "email" | "no_email" | "phone" | "shared";
        OfferList: {
            items: components["schemas"]["Offer"][];
        };
        OfferPage: {
            items: components["schemas"]["Offer"][];
            next_cursor: string | null;
        };
        OfferPayFinding: {
            code: string;
            /** @description `warn` or `info`. A finding never blocks. */
            severity: string;
        };
        /** @description `offer-exists` names the live offer. */
        OfferProblem: components["schemas"]["ProblemDetails"] & {
            /** Format: uuid */
            offer_id?: string;
        };
        /** @description Sent back as `Offer-Proof` on every later request. */
        OfferProofGrant: {
            proof_grant: string;
        };
        /** @description What the page shows before the code of a phone-bound offer is verified. Nothing of the offer. */
        OfferProofPrompt: {
            language: string;
            notice: components["schemas"]["OfferStateNotice"];
            organization_name: string;
        };
        /** @description An acknowledgement only: the handle redeems nothing. */
        OfferProofRequested: {
            handle: string;
        };
        OfferRecipient: {
            changed_since_submission: boolean;
            email: string | null;
            has_email: boolean;
            /** @description Null in `draft`. */
            tag: string | null;
        };
        OfferRejectionRequest: {
            comment?: string | null;
            /** Format: int32 */
            revision: number;
        };
        /** @description What the candidate's offer page reads. */
        OfferState: {
            answer: null | components["schemas"]["OfferStateAnswer"];
            business_unit_name: string;
            disclosure: components["schemas"]["OfferStateDisclosure"];
            expired: boolean;
            /** Format: date-time */
            expires_at: string;
            job_title: string;
            /** @description The language of the letter. */
            language: string;
            letter: components["schemas"]["OfferStateLetter"];
            notice: components["schemas"]["OfferStateNotice"];
            /** @description False when no receipt will be emailed: a shared link, or a candidate without an email. */
            notified_by_email: boolean;
            organization_name: string;
            /** @description `sent_to_candidate`, `accepted`, or `declined`. */
            status: components["schemas"]["OfferStatus"];
            terms: components["schemas"]["OfferStateTerms"];
        };
        OfferStateAnswer: {
            /** Format: date-time */
            answered_at: string;
            signature_name: string | null;
            /** @description `accepted` or `declined`. */
            status: components["schemas"]["OfferStatus"];
        };
        OfferStateDisclosure: {
            locale: string;
            sha256: string;
            text: string;
            /** Format: int32 */
            version: number;
        };
        OfferStateLetter: {
            /** @description The digest of the canonical offer snapshot: the letter and every displayed term. */
            sha256: string;
            text: string;
        };
        OfferStateNotice: {
            privacy_portal_url: string;
        };
        /** @description The terms frozen at submission. */
        OfferStateTerms: {
            additional_terms: string;
            /** Format: int64 */
            base_salary_cents: number;
            contract_type_label: string;
            currency: string;
            salary_period: string;
            /** Format: int64 */
            sign_on_bonus_cents: number | null;
            /** Format: date */
            start_date: string;
            /** Format: int64 */
            variable_pay_target_cents: number | null;
        };
        /** @enum {string} */
        OfferStatus: "draft" | "pending_approver" | "approved" | "sent_to_candidate" | "accepted" | "declined" | "withdrawn";
        /** @description One opening (head) of a job. */
        OpeningBody: {
            /** Format: date-time */
            cancelled_at?: string | null;
            /** Format: date-time */
            filled_at?: string | null;
            /** Format: uuid */
            id: string;
            status: components["schemas"]["OpeningStatusName"];
            /**
             * Format: date
             * @description `YYYY-MM-DD`.
             */
            target_start_date?: string | null;
        };
        /** @description One opening of a job, as a request gives it. */
        OpeningRequest: {
            /**
             * Format: uuid
             * @description An opening of the job, to keep it; without one, a new `open` opening.
             */
            id?: string | null;
            /**
             * Format: date
             * @description `YYYY-MM-DD`, or `null`.
             */
            target_start_date?: string | null;
        };
        /**
         * @description An opening's status.
         * @enum {string}
         */
        OpeningStatusName: "open" | "filled" | "cancelled";
        /**
         * @description An organization role.
         * @enum {string}
         */
        OrgRoleName: "owner" | "admin" | "member";
        /** @description The caller's organization. */
        Organization: {
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            id: string;
            name: string;
            /** @description Fixed at creation. */
            slug: string;
        };
        /** @description An MCP key of the organization. */
        OrganizationMcpKeyBody: components["schemas"]["McpKeyBody"] & {
            user: components["schemas"]["McpKeyUser"];
        };
        OrganizationMcpKeyList: {
            /** @description Newest first. */
            items: components["schemas"]["OrganizationMcpKeyBody"][];
            /** @description Pass it as `cursor` for the next page; `null` on the last page. */
            next_cursor?: string | null;
        };
        /** @description An organization role. */
        OrganizationRoleInfo: {
            id: components["schemas"]["OrgRoleName"];
        };
        PanelInput: {
            user_ids: string[];
        };
        PanelMember: {
            /** Format: date-time */
            requested_at: string;
            status: components["schemas"]["ScorecardStatus"];
            /** Format: date-time */
            submitted_at: string | null;
            user: components["schemas"]["PanelUser"];
        };
        PanelResponse: {
            panel: components["schemas"]["PanelMember"][];
        };
        PanelUser: {
            /** Format: uuid */
            id: string;
            name: string;
        };
        ParsedProfile: {
            languages: components["schemas"]["ProfileLanguageBody"][];
            location: components["schemas"]["ProfileLocationBody"];
            positions: components["schemas"]["ProfilePositionBody"][];
            skills: components["schemas"]["ProfileSkillBody"][];
            /** Format: int32 */
            version: number;
        };
        /** @description A password change by the signed-in user. */
        PasswordChange: {
            current_password: string;
            /** @description 12 to 128 characters, not trimmed, not the email address. */
            new_password: string;
        };
        /** @description A new password set with a reset link. */
        PasswordResetConfirmation: {
            /** @description 12 to 128 characters, not trimmed, not the email address. */
            new_password: string;
            /** @description From the link's fragment. */
            token: string;
        };
        /** @description A password reset request. */
        PasswordResetRequest: {
            /** @description Compared case-insensitively after trimming. */
            email: string;
            locale?: null | components["schemas"]["NoticeLocaleName"];
            /** @description The organization's slug, as the user types it. */
            organization_slug: string;
        };
        /** @description A country's pay transparency rule. */
        PayTransparencyBody: {
            range_required: components["schemas"]["RangeRequiredName"];
            /** @description With `by_subdivision`: whether a remote job needs a range wherever it is located. */
            remote_requires_range: boolean;
            /**
             * @description With `by_subdivision`: the ISO 3166-2 codes whose law requires a range, in alphabetical
             *     order. Empty otherwise.
             */
            subdivisions: string[];
        };
        /** @description The approval the job waits for. */
        PendingApprovalBody: {
            /** Format: uuid */
            id: string;
            /** Format: date-time */
            submitted_at: string;
            submitted_by: components["schemas"]["CreatedByBody"];
        };
        /** @description One row of the matrix. */
        PermissionInfo: {
            /** @description The API key grants that hold it: `admin`, or a business unit role in its unit. */
            api_key_grants: string[];
            /**
             * @description The business unit roles whose holders get it: organization-wide for an organization
             *     permission, in the membership's unit for a business unit permission.
             */
            business_unit_roles: components["schemas"]["BusinessUnitRoleName"][];
            /** @description Such as `jobs.read`. */
            id: string;
            /**
             * @description For an organization permission, the organization roles that hold it (`member`: a member
             *     without any membership). For a business unit permission, the organization roles that
             *     hold it in every unit.
             */
            organization_roles: components["schemas"]["OrgRoleName"][];
            scope: components["schemas"]["PermissionScope"];
        };
        /**
         * @description Where a permission is checked.
         * @enum {string}
         */
        PermissionScope: "organization" | "business_unit";
        /**
         * @description A request as a phone session reads it (ADR 0010 section 5): its ID, kind, status, how it
         *     arrived, and the dates it was created and completed. Never the message, the evaluation, the
         *     answer, who filed it, a deadline or a date the staff set.
         */
        PhoneRequestEntry: {
            /** Format: date-time */
            completed_at?: string | null;
            /** Format: date-time */
            created_at: string;
            /**
             * @description Always `null`: a date computed from the unit's profile alone would differ from the date
             *     the organization works to.
             */
            due_at?: string | null;
            /** Format: uuid */
            id: string;
            /** @description Export, erasure, human review, or dispute. */
            kind: string;
            /** @description How the request arrived: `portal`, `in_person`, `phone_call`, `letter`, or `other`. */
            received_via: string;
            /** @description Awaiting identity check, open, scheduled, completed, or rejected. */
            status: string;
        };
        PipelineApplication: components["schemas"]["PipelineApplicationCard"] & {
            automation_runs: components["schemas"]["PipelineAutomationRun"][];
            distance: null | components["schemas"]["Distance"];
            /** @description Most recent transition first. */
            history: components["schemas"]["PipelineTransition"][];
            intake: null | components["schemas"]["ApplicationIntake"];
            masked_fields: string[];
            /**
             * Format: uuid
             * @description The resume document in effect: the selected one while it is eligible, else the newest
             *     eligible one. Null when the application has none.
             */
            resume_document_id: string | null;
            /** @description Where the application came from, also without submissions. */
            source: components["schemas"]["ApplicationSource"];
        };
        PipelineApplicationCard: {
            /** @description The resume document of the application has an authenticity warning. */
            authenticity_warning: boolean;
            candidate: components["schemas"]["PipelineCandidate"];
            confirmed_after_move: boolean;
            /** Format: date-time */
            created_at: string;
            /** @description The match score. A score never reorders the board. */
            fit: components["schemas"]["FitSummary"];
            /** Format: uuid */
            id: string;
            /** Format: uuid */
            job_id: string;
            /**
             * Format: int64
             * @description Grows with every committed move; a move sends it back.
             */
            revision: number;
            scorecards: components["schemas"]["PipelineScorecardCounts"];
            /** Format: date-time */
            stage_entered_at: string;
            /** Format: uuid */
            stage_id: string;
            unconfirmed: boolean;
        };
        PipelineApplicationPage: {
            items: components["schemas"]["PipelineApplicationCard"][];
            next_cursor: string | null;
        };
        /** @enum {string} */
        PipelineAutomationOutcome: "stage_left" | "candidate_erased" | "no_email" | "no_recipient" | "shared_record" | "send_failed";
        PipelineAutomationRun: {
            /** Format: uuid */
            automation_id: string;
            /** Format: date-time */
            completed_at: string | null;
            /** Format: uuid */
            id: string;
            outcome_code: null | components["schemas"]["PipelineAutomationOutcome"];
            status: components["schemas"]["PipelineAutomationStatus"];
            /** Format: uuid */
            transition_id: string;
            type: components["schemas"]["PipelineAutomationType"];
        };
        /** @enum {string} */
        PipelineAutomationStatus: "pending" | "sending" | "sent" | "skipped" | "failed";
        /** @enum {string} */
        PipelineAutomationType: "send_candidate_email" | "notify_users";
        PipelineBoard: {
            /**
             * @description The live-event position this read covers (spec §7.10): pass it as `after` when
             *     opening the board's stream. Opaque; compare it for equality only.
             */
            events_position: string;
            job: components["schemas"]["PipelineBoardJob"];
            stages: components["schemas"]["PipelineBoardColumn"][];
        };
        PipelineBoardColumn: components["schemas"]["PipelineApplicationPage"] & {
            /** Format: int64 */
            application_count: number;
            /** Format: int64 */
            matched_count?: number;
            stage: components["schemas"]["PipelineStage"];
        };
        PipelineBoardJob: {
            /** Format: uuid */
            id: string;
            status: components["schemas"]["JobStatusName"];
            title: string;
        };
        PipelineCandidate: {
            anonymized: boolean;
            email: string | null;
            full_name: string | null;
            /** Format: uuid */
            id: string;
        };
        /** @description An application intake can return a duplicate application, job state, or pipeline conflict. */
        PipelineIntakeConflict: components["schemas"]["ProblemDetails"] & {
            /**
             * Format: uuid
             * @description The existing application ID, present for application-exists.
             */
            application_id?: string;
        };
        /** @description An application move can return a stage or pipeline conflict. */
        PipelineMoveConflict: components["schemas"]["ProblemDetails"] & {
            /**
             * Format: uuid
             * @description Present for a stage conflict.
             */
            current_stage_id?: string;
            /**
             * Format: uuid
             * @description The offer that holds the application, for `offer-live`.
             */
            offer_id?: string;
            /**
             * Format: int64
             * @description The application's current revision, for a stage conflict.
             */
            revision?: number;
        };
        PipelinePrincipal: {
            /** Format: uuid */
            id: string;
            kind: components["schemas"]["PipelinePrincipalKind"];
        };
        /** @enum {string} */
        PipelinePrincipalKind: "user" | "api_key" | "candidate";
        PipelineScorecardCounts: {
            /** Format: int32 */
            requested: number;
            /** Format: int32 */
            submitted: number;
        };
        /** @enum {string} */
        PipelineScorecardFilter: "pending" | "complete" | "none";
        PipelineStage: {
            /** Format: date-time */
            archived_at: string | null;
            category: components["schemas"]["PipelineStageCategory"];
            /** Format: date-time */
            created_at: string;
            default_key: null | components["schemas"]["PipelineStageDefaultKey"];
            entry_automations: components["schemas"]["StageEntryAutomation"][];
            has_scorecard_template: boolean;
            /** Format: uuid */
            id: string;
            /** Format: uuid */
            job_id: string;
            name: string | null;
            position: string;
            /** Format: date-time */
            updated_at: string;
        };
        /** @enum {string} */
        PipelineStageCategory: "active" | "hired" | "rejected";
        /** @enum {string} */
        PipelineStageDefaultKey: "applied" | "screening" | "interview" | "offer" | "hired" | "rejected";
        PipelineStages: {
            items: components["schemas"]["PipelineStage"][];
        };
        PipelineTransition: {
            /** Format: uuid */
            bulk_move_id: string | null;
            /** Format: uuid */
            from_stage_id: string | null;
            /** Format: uuid */
            id: string;
            /** Format: date-time */
            moved_at: string;
            moved_by: components["schemas"]["PipelinePrincipal"];
            /** Format: uuid */
            to_stage_id: string;
        };
        /** @description An AI evaluation of the candidate's data, from the AI audit log. */
        PortalAiEvaluation: {
            feature: string;
            /** Format: uuid */
            id: string;
            model: string;
            /** Format: date-time */
            occurred_at: string;
            provider: string;
            purpose: components["schemas"]["PurposeBody"];
        };
        PortalAiEvaluationList: {
            /** @description Newest first. */
            items: components["schemas"]["PortalAiEvaluation"][];
            /** @description `null` on the last page. */
            next_cursor?: string | null;
        };
        PortalApplication: {
            business_unit_name: string;
            /** Format: date-time */
            created_at: string;
            evaluation: null | components["schemas"]["PortalEvaluation"];
            /** Format: uuid */
            id: string;
            job: components["schemas"]["PortalApplicationJob"];
        };
        PortalApplicationJob: {
            title: string;
        };
        PortalApplicationList: {
            items: components["schemas"]["PortalApplication"][];
            omitted: components["schemas"]["ExportOmission"][];
            /** @description `partial` when `omitted` says that an evaluation was left out. */
            status: components["schemas"]["PortalApplicationsStatus"];
        };
        /** @enum {string} */
        PortalApplicationsStatus: "complete" | "partial";
        /** @description The candidate's own record. */
        PortalCandidateBody: {
            /** @description `null` for a candidate who holds no email. */
            email?: string | null;
            full_name: string;
            locale: components["schemas"]["CandidateLocale"];
            /** @description `null` for a candidate who holds no phone. */
            phone?: string | null;
        };
        /**
         * @description What the portal may offer without signing in. Organization-level facts, never data about
         *     anyone: they read configuration only, no counter and no lane.
         */
        PortalCapabilities: {
            /** @description The organization has a code channel: the career site's form offers the phone as a key. */
            phone_form: boolean;
            /** @description The organization has a code channel: the portal offers "Text me a code". */
            phone_sign_in: boolean;
        };
        /** @description The answer to a code request: the same shape for every request. */
        PortalCodeAccepted: {
            /** @description 32 random bytes, base64url. Send it with the code to `POST /v1/portal/codes/verify`. */
            challenge_token: string;
        };
        /** @description The handle of a recovery link and the code of the same message. */
        PortalCodeRecoverRequest: {
            /** @description The 6 digits that were sent with the link. */
            code: string;
            /** @description The handle in the fragment of the recovery link. */
            handle: string;
        };
        /** @description A request for a sign-in code. */
        PortalCodeRequest: {
            /** @description The language of the message: `en-US` (default) or `pt-BR`. */
            locale?: string | null;
            /** @description The organization's slug, from the portal's address. */
            organization_slug: string;
            /**
             * @description The number, in international form (`+`, country code, number) or national form with
             *     `phone_country_code`.
             */
            phone: string;
            /** @description The ISO 3166-1 alpha-2 country of a national number. */
            phone_country_code?: string | null;
        };
        /** @description A selection token to redeem. */
        PortalCodeSelectRequest: {
            selection_token: string;
        };
        /** @description The units that hold a verified number; no session is open yet. */
        PortalCodeUnits: {
            units: components["schemas"]["PortalUnitChoice"][];
        };
        /** @description What a verified code answers. */
        PortalCodeVerified: components["schemas"]["PortalMe"] | components["schemas"]["PortalCodeUnits"] | components["schemas"]["ApplicationConfirmation"];
        /** @description A code to check. */
        PortalCodeVerifyRequest: {
            challenge_token: string;
            /** @description The 6 digits that were sent. */
            code: string;
        };
        /** @description Confirmation returns the requested export attachment or the erasure receipt. */
        PortalConfirmation: components["schemas"]["CandidateExport"] | components["schemas"]["ErasureBody"];
        /** @description The state of one purpose, as the candidate sees it. */
        PortalConsentState: {
            /** Format: date-time */
            expires_at?: string | null;
            /**
             * Format: uuid
             * @description The latest ledger row, whose receipt `getPortalConsentReceipt` returns. `null` for
             *     `none`.
             */
            receipt_id?: string | null;
            /** Format: date-time */
            since?: string | null;
            status: components["schemas"]["ConsentStatusBody"];
        };
        /** @description The state of every purpose, as the candidate sees it. */
        PortalConsents: {
            ai_scoring: components["schemas"]["PortalConsentState"];
            interview_recording: components["schemas"]["PortalConsentState"];
            talent_pool: components["schemas"]["PortalConsentState"];
        };
        /** @description The controller: the organization and the business unit that hold the candidate's data. */
        PortalController: {
            business_unit_name: string;
            /** @description ISO 3166-1 alpha-2. */
            country_code: string;
            organization_name: string;
            /** @description `null` when the unit has none; the notices then point to the portal. */
            privacy_contact_email?: string | null;
        };
        /** @description The candidate confirms erasure using the reference of the overview they saw. */
        PortalErasureRequest: {
            /** @description Must be `true`. */
            confirm: boolean;
            /** @description Reference from the displayed overview; required after session authentication. */
            session_reference: string;
        };
        PortalEvaluation: {
            /** Format: uuid */
            ai_audit_entry_id: string;
            criteria: components["schemas"]["PortalEvaluationCriterion"][];
            /** Format: date-time */
            evaluated_at: string;
            human_review: null | components["schemas"]["PortalEvaluationReview"];
        };
        /** @description One criterion in plain language. Never a score, a weight, or a rank. */
        PortalEvaluationCriterion: {
            dimension: components["schemas"]["ExplanationDimension"];
            name: string;
            /** @description `unverified` marks a downgraded item: the statement was not found in the resume. */
            polarity: components["schemas"]["ExplanationPolarity"];
            /** @description The resume's own words, only when the quote is verified or relocated. */
            quote: string | null;
            statement: string;
        };
        /** @description The human review request filed on an evaluation. */
        PortalEvaluationReview: {
            /** Format: uuid */
            request_id: string;
            /** @description Awaiting identity check, open, scheduled, completed, or rejected. */
            status: string;
        };
        /** @description A magic link request. */
        PortalLinkRequest: {
            /**
             * @description Compared case-insensitively after trimming. A magic link goes to an email address, so a
             *     request without one is answered like an address no candidate holds: `202`, nothing sent.
             *     A candidate without an email signs in with a one-time code to their phone instead.
             */
            email?: string | null;
            /** @description The organization's slug, from the portal's address. */
            organization_slug: string;
        };
        /** @description What the privacy portal shows the signed-in candidate. */
        PortalMe: {
            /** @description The AI evaluations of the candidate's data, newest first. `null` in a phone session. */
            ai_evaluations?: components["schemas"]["PortalAiEvaluation"][] | null;
            /**
             * @description Passed to `GET /v1/portal/ai-evaluations` to read the evaluations older than the latest
             *     50 above. `null` when there are none, and in a phone session.
             */
            ai_evaluations_next_cursor?: string | null;
            /** @description Whether the portal should offer the consent grant now. */
            can_grant_consent: boolean;
            candidate?: null | components["schemas"]["PortalCandidateBody"];
            consents: components["schemas"]["PortalConsents"];
            controller: components["schemas"]["PortalController"];
            /** @description Why not: `not_enrolled`, `sign_in_again`, or `shared_number`. `null` when it can. */
            grant_blocked_reason?: string | null;
            notices: components["schemas"]["PortalNotices"];
            profile: components["schemas"]["PortalProfile"];
            /** @description Privacy requests of the signed-in candidate. */
            requests: components["schemas"]["PortalPrivacyRequest"][];
            /** @description Opaque, non-secret reference to the session that supplied this overview. */
            session_reference: string;
            /** @description `email_link`, `phone_code`, or `recovery_code`; the last two are phone sessions. */
            signed_in_with: string;
        };
        /** @description The privacy notice and one notice per purpose. */
        PortalNotices: {
            ai_scoring: components["schemas"]["NoticeBody"];
            interview_recording: components["schemas"]["NoticeBody"];
            privacy: components["schemas"]["NoticeBody"];
            talent_pool: components["schemas"]["NoticeBody"];
        };
        /** @description A privacy request of the candidate. */
        PortalPrivacyRequest: {
            /** Format: date-time */
            completed_at?: string | null;
            completeness?: null | components["schemas"]["PrivacyRequestCompleteness"];
            /** Format: date-time */
            created_at: string;
            /**
             * Format: date-time
             * @description `null` in a phone session, at every tier.
             */
            due_at?: string | null;
            /** @description Absent in a phone session, which never learns whether an answer exists. */
            has_response?: boolean | null;
            /** Format: uuid */
            id: string;
            /** @description `export`, `erasure`, `human_review`, or `dispute`. */
            kind: string;
            /** @description How the request arrived: `portal`, `in_person`, `phone_call`, `letter`, or `other`. */
            received_via: string;
            /** @description `awaiting_identity_check`, `open`, `scheduled`, `completed`, or `rejected`. */
            status: string;
        };
        /** @description The effective privacy profile's deadlines and the candidate's dates. */
        PortalProfile: {
            /**
             * Format: date-time
             * @description The end of the legal hold after the last activity. `null` without a legal hold, and in a
             *     phone session.
             */
            legal_hold_until?: string | null;
            response_days: components["schemas"]["ResponseDays"];
            /**
             * Format: date-time
             * @description When the candidate's data is due for anonymization. `null` in a phone session.
             */
            retention_until?: string | null;
        };
        /**
         * @description The body of a request a portal session reads: the full entry in a link session, the status-only
         *     projection in a phone session.
         */
        PortalRequestBody: components["schemas"]["RequestEntry"] | components["schemas"]["PhoneRequestEntry"];
        PortalRequestDetail: components["schemas"]["PortalRequestBody"] & {
            /** @description The answer, when staff resolved the request. Only a signed-in link session can read it. */
            response?: string | null;
        };
        /** @description A magic link to redeem. */
        PortalSessionRequest: {
            /** @description From the link's fragment. */
            token: string;
        };
        /** @description One unit that holds the number. */
        PortalUnitChoice: {
            business_unit_name: string;
            /** @description Single use, valid for 10 minutes. */
            selection_token: string;
        };
        PostingPrincipal: {
            /** Format: uuid */
            id: string;
            kind: components["schemas"]["PostingPrincipalKind"];
        };
        /** @enum {string} */
        PostingPrincipalKind: "user" | "api_key";
        /**
         * @description Who created a job.
         * @enum {string}
         */
        PrincipalKind: "user" | "api_key";
        /** @description The privacy notice of a candidate: whether it was given, and whether it is overdue. */
        PrivacyNoticeBody: {
            /**
             * Format: date-time
             * @description When the notice was sent, or the date staff recorded that it was given.
             */
            at?: string | null;
            /**
             * Format: date-time
             * @description The legal deadline: the candidate's creation plus 30 days. A correction never moves it.
             */
            due_at?: string | null;
            /**
             * @description For `sent`: `email`. For `ambiguous`: `email`. For `undelivered`: `no_address` or
             *     `channel_unavailable`. For `recorded`: `in_person`, `phone_call`, `letter`, or `other`.
             */
            outcome?: string | null;
            /**
             * @description Whether the person is still owed the notice and its deadline has come. A notice reopened
             *     after its deadline is overdue at once and stays overdue until the replacement is accepted.
             */
            overdue: boolean;
            /**
             * @description `pending` (an email not yet accepted by the provider, or a notice reopened by a correction
             *     of the address it went to), `sent`, `ambiguous` (a send that may or may not have reached
             *     the person: give the notice another way), `undelivered`, or `recorded` (staff gave it
             *     outside Veytor).
             */
            status: string;
        };
        PrivacyRequest: {
            /** Format: uuid */
            ai_audit_entry_id: string | null;
            /** Format: uuid */
            business_unit_id: string;
            /** Format: uuid */
            candidate_id: string;
            /** Format: date-time */
            completed_at: string | null;
            /** Format: date-time */
            created_at: string;
            deadline_status: string;
            /** Format: date-time */
            due_at: string;
            /** Format: uuid */
            id: string;
            kind: string;
            requested_by: string;
            resolution: string | null;
            status: string;
        };
        /** @enum {string} */
        PrivacyRequestCompleteness: "complete" | "partial";
        PrivacyRequestReport: {
            deadline_adherence: components["schemas"]["DeadlineAdherence"][];
            register: components["schemas"]["PrivacyRequest"][];
        };
        /**
         * @description An RFC 7807 Problem Details body: the body of every error response
         *     (`application/problem+json`).
         */
        ProblemDetails: {
            /** @description The readiness check results. Only on `not-ready`. */
            checks?: components["schemas"]["Check"][];
            /**
             * @description The cause, on a problem type that has more than one, such as `password-required`; on
             *     `webhook-url-rejected`, the URL rule.
             */
            code?: string;
            /**
             * @description The keys of the request that another candidate holds, each with that candidate, for the
             *     keys the caller may see; empty when it may see none. Only on `candidate-key-held`.
             */
            conflicts?: components["schemas"]["KeyConflict"][];
            /** @description An `en-US` explanation that is safe to show to an end user. */
            detail: string;
            /** @description The invalid fields. Only on `validation-failed`. */
            errors?: components["schemas"]["FieldError"][];
            /** @description The request path. */
            instance?: string;
            /**
             * Format: int32
             * @description The HTTP status code.
             */
            status: number;
            /** @description A short, fixed summary of the problem type. */
            title: string;
            /** @description The request ID, also sent in the `x-request-id` response header. */
            trace_id?: string;
            /** @description A stable URI that identifies the problem type, such as `urn:talvoro:problem:not-found`. */
            type: string;
        };
        ProfileLanguageBody: {
            language: string;
            level: string | null;
        };
        ProfileLocationBody: {
            city: string | null;
            country_code: string | null;
            postal_code: string | null;
        };
        ProfilePositionBody: {
            employer: string | null;
            /** @description Null while current. */
            end: string | null;
            /** @description A month, `YYYY-MM`. */
            start: string;
            title: string;
        };
        ProfileSkillBody: {
            name: string;
            windows: components["schemas"]["SkillWindowBody"][];
        };
        /**
         * @description A job proposal drafted by the AI Job Architect. IDs are assigned by the server; the weights
         *     sum to exactly 100. Nothing is stored until a person applies it with `PATCH`.
         */
        ProposalBody: {
            criteria: components["schemas"]["CriterionBody"][];
            /** @description Plain text, never HTML. */
            description: string;
            knockout_questions: components["schemas"]["KnockoutQuestionBody"][];
            scorecard_template: components["schemas"]["ScorecardTemplateBody"];
            title: string;
        };
        /** @description The business unit that opens a job, by its public display name only. */
        PublicBusinessUnitBody: {
            /** @description The unit's `branding_config.display_name`, else the organization's name. */
            display_name: string;
        };
        PublicCareerSite: {
            blocks: components["schemas"]["CareerSiteBlock"][];
            career_site_slug: string;
            display_name: string;
            language: components["schemas"]["JobLanguageName"];
            /** Format: date-time */
            published_at: string;
            theme: components["schemas"]["PublicCareerSiteTheme"];
        };
        PublicCareerSiteListing: {
            career_site_slug: string;
            display_name: string;
        };
        PublicCareerSiteTheme: {
            font_pair: components["schemas"]["CareerSiteFontPair"];
            /**
             * Format: uri
             * @description External image URL supplied by staff. Render only as an image with no-referrer.
             */
            logo_url: string | null;
            palette: components["schemas"]["CareerSitePalette"];
            surfaces: components["schemas"]["CareerSiteSurfaces"];
            theme_mode: components["schemas"]["CareerSiteThemeMode"];
        };
        PublicCareerSites: {
            items: components["schemas"]["PublicCareerSiteListing"][];
        };
        /** @description A contract type of the job's pack. */
        PublicContractTypeBody: {
            id: string;
            /** @description The `en-US` label. */
            label: string;
        };
        /** @description A job's public page. */
        PublicJobBody: components["schemas"]["PublicJobSummaryBody"] & {
            /**
             * @description Plain text: blank lines separate paragraphs, and lines starting with `- ` are list items.
             *     Never HTML.
             */
            description: string;
            /** @description The `form_revision` of the application form. */
            form_revision?: string;
            /**
             * @description The schema.org `JobPosting` of the job. Escape `<`, `>`, `&`, U+2028, and U+2029 as
             *     `\u` sequences before writing it into a `script` element. `null` only when the server has
             *     no public origin configured.
             */
            posting_json_ld: {
                [key: string]: unknown;
            } | null;
            requirements: components["schemas"]["PublicRequirementBody"][];
        };
        /** @description A page of an organization's open jobs. */
        PublicJobListBody: {
            /** @description Present when `career_site` was given: what its open roles can be filtered by. */
            facets?: components["schemas"]["CareerSiteJobFacets"];
            /** @description Newest `opened_at` first. */
            items: components["schemas"]["PublicJobSummaryBody"][];
            /** @description Pass it as `cursor` for the next page; `null` on the last page. */
            next_cursor?: string | null;
            organization: components["schemas"]["PublicOrganizationBody"];
        };
        /** @description A job in the public list. */
        PublicJobSummaryBody: {
            business_unit: components["schemas"]["PublicBusinessUnitBody"];
            /** @description The unit's slug when its career site is published. */
            career_site_slug?: string | null;
            contract_type?: null | components["schemas"]["PublicContractTypeBody"];
            department?: string | null;
            /** Format: uuid */
            id: string;
            language: components["schemas"]["JobLanguageName"];
            location: components["schemas"]["LocationBody"];
            /**
             * Format: date-time
             * @description When the job was approved.
             */
            opened_at: string;
            salary?: null | components["schemas"]["SalaryBody"];
            title: string;
            workplace_type: components["schemas"]["WorkplaceTypeName"];
        };
        /** @description The organization a public page belongs to. */
        PublicOrganizationBody: {
            name: string;
        };
        /** @description A requirement of a job: no ID and no weight. */
        PublicRequirementBody: {
            description: string;
            must_have: boolean;
            name: string;
        };
        PublishCareerSiteRevision: {
            /**
             * Format: uuid
             * @description Required. Use null before the first publication.
             */
            expected_published_revision_id: string | null;
        };
        /**
         * @description A consent purpose.
         * @enum {string}
         */
        PurposeBody: "ai_scoring" | "interview_recording" | "talent_pool";
        /** @description A complete LLM provider configuration. */
        PutLlmCredentials: {
            /**
             * @description The provider key, 1 to 4096 characters. Write-only: omit it (or send `null`) to keep the
             *     stored key while `provider` and `base_url` stay the same. When either changes, a provider
             *     that needs a key needs it again, and for `ollama` the stored key is removed. Storing one
             *     needs `SECRETS_ENCRYPTION_KEYS` on the server.
             */
            api_key?: string | null;
            /**
             * @description An `http` or `https` URL without credentials, a query, or a fragment; `null` or absent
             *     for the provider's default endpoint.
             */
            base_url?: string | null;
            /** @description 1 to 200 characters; `null` or absent for none. */
            embedding_model?: string | null;
            /**
             * @description The `version` the caller read, or `null` when it saw no configuration. Leave it out to
             *     replace whatever is stored.
             */
            expected_version?: string | null;
            /** @description 1 to 200 characters. */
            model: string;
            provider: components["schemas"]["LlmProviderName"];
        };
        /** @description The whole set of questions, replacing the stored one. */
        PutScreeningQuestions: {
            /** @description 1 to 10 questions. */
            questions: components["schemas"]["ScreeningQuestionRequest"][];
        };
        /**
         * @description A complete OIDC provider configuration. A secret is required on the first save or when the
         *     issuer or client ID changes. Omit it to retain the secret for the same issuer and client ID.
         */
        PutSsoConfiguration: {
            allowed_email_domains: string[];
            client_id: string;
            client_secret?: string | null;
            enabled: boolean;
            /**
             * @description The `version` the caller read, or `null` when it saw no configuration. Leave it out to
             *     replace whatever is stored.
             */
            expected_version?: string | null;
            issuer: string;
        };
        /** @description A new ceiling for today. */
        RaiseToday: {
            /**
             * Format: int64
             * @description Above today's ceiling and at most 10,000: the difference adds to the recovery lane only.
             */
            today_ceiling: number;
        };
        /**
         * @description When a salary range is required.
         * @enum {string}
         */
        RangeRequiredName: "always" | "never" | "by_subdivision";
        RankedApplication: {
            /** Format: uuid */
            application_id: string;
            candidate: components["schemas"]["PipelineCandidate"];
            fit: components["schemas"]["FitSummary"];
            /** Format: uuid */
            stage_id: string;
        };
        /** @description The `/readyz` body when every check passes. */
        Readiness: {
            checks: components["schemas"]["Check"][];
            status: components["schemas"]["ReadyStatus"];
        };
        /** @enum {string} */
        ReadyStatus: "ready";
        /** @description The notice a receipt proves. */
        ReceiptNoticeBody: {
            locale: components["schemas"]["CandidateLocale"];
            /** @description `us`, `eu`, `br`, or `generic`. */
            pack: string;
            sha256: string;
            /**
             * @description The notice as shown, filled for this controller. `null` when this build no longer has
             *     that version.
             */
            text?: string | null;
            /** Format: int32 */
            version: number;
        };
        /** @description How and when staff gave an outstanding privacy notice outside Veytor. */
        RecordPrivacyNotice: {
            /** Format: date */
            given_on: string;
            /** @example letter */
            received_via: string;
        };
        /** @description A request that arrived outside the portal. */
        RecordRequest: {
            /**
             * Format: uuid
             * @description Only for a human review.
             */
            ai_audit_entry_id?: string | null;
            /** @description Must be `true`: the user checked the person's identity. */
            identity_checked: boolean;
            /** @description `export`, `erasure`, `human_review`, or `dispute`. */
            kind: string;
            /** @description An optional summary by staff, erased by anonymization. */
            message?: string | null;
            /** @description `true` when the user also checked that the person holds the candidate's current phone. */
            phone_checked?: boolean;
            /**
             * Format: int32
             * @description The `phone_revision` the user saw; required with `phone_checked`.
             */
            phone_revision?: number | null;
            /**
             * Format: date
             * @description The day the request arrived, from the candidate's creation through today.
             */
            received_on: string;
            /** @description `in_person`, `phone_call`, `letter`, or `other`. */
            received_via: string;
        };
        /** @description A withdrawal the person asked for outside the portal. */
        RecordWithdrawal: {
            /** @description Must be `true`: the user checked the person's identity. */
            identity_checked: boolean;
            /**
             * Format: date
             * @description The day the person asked, from the candidate's creation through today.
             */
            received_on: string;
            /** @description `in_person`, `phone_call`, `letter`, or `other`. */
            received_via: string;
        };
        /** @enum {string} */
        RediscoveryFailureCode: "job_not_open" | "job_changed" | "provider_error";
        /** @enum {string} */
        RediscoveryRunStatus: "pending" | "succeeded" | "skipped" | "failed";
        /** @enum {string} */
        RediscoverySemanticUse: "used" | "unavailable";
        /** @enum {string} */
        RediscoverySourceChannel: "talent_rediscovery";
        RediscoverySuggestion: {
            candidate: components["schemas"]["CandidateContact"];
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            id: string;
            /** Format: uuid */
            job_id: string;
            justification: components["schemas"]["MatchJustification"];
            /** Format: int32 */
            rank: number;
            source_channel: components["schemas"]["RediscoverySourceChannel"];
            status: components["schemas"]["RediscoverySuggestionStatus"];
        };
        /** @enum {string} */
        RediscoverySuggestionStatus: "suggested" | "added" | "dismissed" | "superseded";
        /** @enum {string} */
        RediscoveryTrigger: "job_opened" | "job_reopened";
        /** @description The caller's link to one job. */
        ReferralLink: {
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            id: string;
            /** Format: uuid */
            job_id: string;
            /**
             * Format: uri
             * @description The public job page with the link's `ref` code.
             */
            url: string;
        };
        /** @description One of the caller's own links. It never names a candidate or an application. */
        ReferralLinkItem: {
            /**
             * Format: int64
             * @description The applications attributed to the link. An unconfirmed submission is not one.
             */
            applications: number;
            /** Format: uuid */
            id: string;
            job: components["schemas"]["ReferralLinkJob"];
            /** Format: uri */
            url: string;
        };
        ReferralLinkJob: {
            /** Format: uuid */
            id: string;
            status: components["schemas"]["JobStatusName"];
            title: string;
        };
        ReferralLinkList: {
            /** @description Newest first. */
            items: components["schemas"]["ReferralLinkItem"][];
            /** @description Pass it as `cursor` for the next page; `null` on the last page. */
            next_cursor: string | null;
        };
        /** @enum {string} */
        RejectReasonName: "malformed" | "bad_signature" | "invalid_payload";
        /** @description The rejection of a pending submission. */
        RejectRequest: {
            /**
             * Format: uuid
             * @description The pending approval, as `pending_approval.id` of the job names it.
             */
            approval_id: string;
            /** @description Why the job is rejected: 1 to 1,000 characters, visible in the approvals list. */
            comment: string;
        };
        /** @description A configured key that was rejected. It names no organization. */
        RejectedLicenseKey: {
            /**
             * Format: int64
             * @description The 1-based place of the key in the configured list.
             */
            position: number;
            reason: components["schemas"]["RejectReasonName"];
        };
        RequestEntry: {
            /** Format: uuid */
            ai_audit_entry_id?: string | null;
            /** Format: uuid */
            business_unit_id: string;
            /** Format: uuid */
            candidate_id: string;
            /** Format: date-time */
            completed_at?: string | null;
            completeness?: null | components["schemas"]["PrivacyRequestCompleteness"];
            /** Format: date-time */
            created_at: string;
            /** Format: date-time */
            due_at: string;
            /** Format: date-time */
            execute_after?: string | null;
            /** Format: uuid */
            id: string;
            /**
             * @description For a request that left `awaiting_identity_check` or that staff recorded: `staff_check` or
             *     `email_link`.
             */
            identity_confirmed_via?: string | null;
            /** @description Export, erasure, human review, or dispute. */
            kind: string;
            message?: string | null;
            /** @description An open or scheduled request whose deadline has passed. */
            overdue: boolean;
            /** @description For a request staff recorded: `in_person`, `phone_call`, `letter`, or `other`. */
            received_via?: string | null;
            /** @description Candidate or staff. */
            requested_by: string;
            resolution?: null | components["schemas"]["ReviewResolution"];
            /** Format: uuid */
            resolved_by?: string | null;
            /** @description Awaiting identity check, open, scheduled, completed, or rejected. */
            status: string;
        };
        RequestList: {
            items: components["schemas"]["RequestEntry"][];
        };
        RequestStage: {
            default_key: string | null;
            /** Format: uuid */
            id: string;
            name: string | null;
        };
        RequestedJobReference: {
            /** Format: uuid */
            id: string;
            title: string;
        };
        /** @description The job's weighted criteria. */
        RequirementsBody: {
            criteria: components["schemas"]["CriterionBody"][];
        };
        /** @description The job's weighted criteria: 0 to 20 while a draft. */
        RequirementsRequest: {
            criteria?: components["schemas"]["CriterionRequest"][];
        };
        /** @description How to resend an invitation. The whole body is optional. */
        ResendInvitation: {
            locale?: null | components["schemas"]["NoticeLocaleName"];
        };
        ResolveReview: {
            resolution: components["schemas"]["ReviewResolution"];
            response: string;
        };
        /** @description Response deadlines for each right, in calendar days. */
        ResponseDays: {
            /** Format: int32 */
            erasure: number;
            /** Format: int32 */
            export: number;
            /** Format: int32 */
            review: number;
        };
        ResumeAuthenticity: {
            /** Format: int32 */
            hidden_text_removed: number;
            warnings: components["schemas"]["ResumeWarning"][];
        };
        /** @enum {string} */
        ResumeDocumentChannel: "staff_upload" | "api_upload" | "fast_apply" | "inbound_email";
        /** @enum {string} */
        ResumeDocumentReviewStatus: "accepted" | "pending_review";
        /** @enum {string} */
        ResumeExtractor: "pdf_text" | "docx_text" | "vision_ocr";
        /** @description Offsets are UTF-16 code units into the source text. */
        ResumePage: {
            /** Format: int32 */
            end: number;
            /** Format: int32 */
            page: number;
            /** Format: int32 */
            start: number;
        };
        ResumeParse: components["schemas"]["ResumeParseSummary"] & {
            authenticity: components["schemas"]["ResumeAuthenticity"];
            masked_fields: string[];
            pages: components["schemas"]["ResumePage"][];
            profile: null | components["schemas"]["ParsedProfile"];
            /** Format: date */
            received_on: string;
            /** @description Untrusted text. Show it as plain text. */
            source_text: string | null;
        };
        /** @enum {string} */
        ResumeParseFailureCode: "no_text_layer" | "unreadable" | "too_large" | "no_text" | "invalid_profile" | "ai_not_configured" | "capability_unsupported" | "provider_error";
        ResumeParseList: {
            /** @description Newest first. */
            items: components["schemas"]["ResumeParseSummary"][];
            /** Format: uuid */
            latest_parse_id: string | null;
        };
        /** @enum {string} */
        ResumeParseStatus: "pending" | "awaiting_consent" | "succeeded" | "failed";
        ResumeParseSummary: {
            /** Format: date-time */
            completed_at: string | null;
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            document_id: string;
            extractor: components["schemas"]["ResumeExtractor"];
            failure_code: null | components["schemas"]["ResumeParseFailureCode"];
            /** Format: uuid */
            id: string;
            status: components["schemas"]["ResumeParseStatus"];
            warning_codes: components["schemas"]["AuthenticityWarningCode"][];
        };
        ResumeUpload: {
            document?: null | components["schemas"]["ResumeUploadOptions"];
            /**
             * Format: binary
             * @description PDF, DOCX, JPEG, or PNG by magic bytes, at most 10 MiB.
             */
            resume: string;
        };
        ResumeUploadOptions: {
            /** Format: uuid */
            application_id?: string | null;
        };
        ResumeWarning: {
            code: components["schemas"]["AuthenticityWarningCode"];
            /** Format: int32 */
            end: number | null;
            /** @description Candidate PII. Show it as plain text. */
            excerpt: string | null;
            limits: components["schemas"]["HiddenTextLimitCode"][];
            /** Format: int32 */
            page: number;
            /** Format: int32 */
            start: number | null;
        };
        /** @description Retention after last activity, in days. Always `min_days <= default_days <= max_days`. */
        RetentionDays: {
            /**
             * Format: int32
             * @description The retention of a business unit that has not chosen one.
             */
            default_days: number;
            /**
             * Format: int32
             * @description The longest retention a business unit may choose.
             */
            max_days: number;
            /**
             * Format: int32
             * @description The shortest retention a business unit may choose.
             */
            min_days: number;
        };
        RetentionSetting: {
            archived: boolean;
            /** Format: uuid */
            business_unit_id: string;
            country_code: string;
            /** Format: int32 */
            effective_days: number;
            /** Format: int32 */
            legal_hold_days: number;
            /** Format: int32 */
            own_days: number | null;
            /** Format: int32 */
            pack_default_days: number;
            /** Format: int32 */
            pack_max_days: number;
            /** Format: int32 */
            pack_min_days: number;
        };
        /** @enum {string} */
        ReviewKind: "human_review" | "dispute" | "export" | "erasure";
        ReviewOutcome: {
            resolution: string | null;
            status: string;
            /** Format: int64 */
            total: number;
        };
        /** @enum {string} */
        ReviewResolution: "confirmed" | "changed" | "not_applicable";
        ReviewResumeDocument: {
            decision: components["schemas"]["DocumentReviewDecision"];
        };
        /** @description Response deadlines per right, in calendar days. */
        RightsResponseDays: {
            /** Format: int32 */
            erasure: number;
            /** Format: int32 */
            export: number;
            /** Format: int32 */
            review: number;
        };
        /** @description The built-in roles and what each may do. The same in both editions. */
        RoleMatrix: {
            /** @description One per membership, for `member` users only. */
            business_unit_roles: components["schemas"]["BusinessUnitRoleInfo"][];
            /** @description One per user. */
            organization_roles: components["schemas"]["OrganizationRoleInfo"][];
            /** @description Every permission, in a fixed order. */
            permissions: components["schemas"]["PermissionInfo"][];
        };
        /**
         * @description What a guardrail rule protects.
         * @enum {string}
         */
        RuleCategoryName: "age" | "sex_or_gender" | "pregnancy_or_family" | "marital_status" | "race_or_color" | "national_origin_or_citizenship" | "religion" | "disability" | "sexual_orientation" | "appearance" | "pay" | "location";
        /**
         * @description A salary range in minor units of `currency` (cents for USD, EUR, and BRL; whole yen for
         *     JPY).
         */
        SalaryBody: {
            /** @description ISO 4217, such as `BRL`. */
            currency: string;
            /**
             * Format: int64
             * @description Equal to `min_cents` for a fixed pay.
             */
            max_cents: number;
            /** Format: int64 */
            min_cents: number;
            period: components["schemas"]["SalaryPeriodName"];
        };
        /**
         * @description The period a salary is stated for.
         * @enum {string}
         */
        SalaryPeriodName: "year" | "month" | "week" | "day" | "hour";
        SaveCareerSiteRevision: {
            document: components["schemas"]["CareerSiteDocument"];
            language: components["schemas"]["JobLanguageName"];
            /** Format: uuid */
            parent_revision_id?: string | null;
        };
        SchedulingBooking: {
            /** Format: date-time */
            ends_at: string;
            /**
             * Format: uuid
             * @description The revision of the booking: a reschedule or a cancel names it.
             */
            id: string;
            interviewer_display_name: string;
            reminder_channel: components["schemas"]["SchedulingReminderChannel"];
            /** Format: date-time */
            starts_at: string;
            /** @description The IANA time zone the candidate chose. */
            time_zone: string;
            /** @description Null until the calendar event holds a meeting link. */
            video_url: string | null;
        };
        /** @description The `409` of a booking, a reschedule and a cancel. */
        SchedulingConflict: components["schemas"]["ProblemDetails"] & {
            /**
             * @description The current state. Always present on `booking-changed` and
             *     `reminder-destination-changed`, and absent, not `null`, on every other `409`.
             */
            scheduling?: components["schemas"]["SchedulingState"];
        };
        SchedulingInterview: {
            /** Format: int32 */
            duration_minutes: number;
            /** @description Null once the candidate's data is erased. */
            title: string | null;
        };
        SchedulingNotice: {
            privacy_portal_url: string;
        };
        /** @enum {string} */
        SchedulingReminderChannel: "email" | "whatsapp" | "sms" | "none";
        /**
         * @description A reminder channel the candidate may choose. The last three members are null for `email` and
         *     `none`.
         */
        SchedulingReminderOption: {
            channel: components["schemas"]["SchedulingReminderChannel"];
            /** @description The consent sentence in the state's locale, shown as received. */
            consent_text: string | null;
            /** @description The candidate's number, masked to its last two digits. */
            destination_hint: string | null;
            /** @description Opaque. Sent back with the booking. */
            reminder_offer: string | null;
        };
        SchedulingSlot: {
            /** Format: date-time */
            starts_at: string;
        };
        SchedulingSlots: {
            /** Format: int32 */
            duration_minutes: number;
            /** Format: date-time */
            server_now: string;
            slots: components["schemas"]["SchedulingSlot"][];
        };
        /** @description What the candidate's booking page reads. */
        SchedulingState: {
            booking: null | components["schemas"]["SchedulingBooking"];
            /**
             * Format: date-time
             * @description The server's time at the answer plus the link's horizon, so it moves with each answer.
             */
            horizon_end: string;
            interview: components["schemas"]["SchedulingInterview"];
            job_title: string;
            /** @description The language of the page. */
            locale: string;
            notice: components["schemas"]["SchedulingNotice"];
            organization_name: string;
            reminder_channels: components["schemas"]["SchedulingReminderOption"][];
            /** Format: int32 */
            reschedules_left: number;
            status: components["schemas"]["SchedulingStateStatus"];
        };
        /**
         * @description The status of a link. `cancelled` appears only in the answer to the page's own cancel: every
         *     later request on that link, and every other link state, answers `401`.
         * @enum {string}
         */
        SchedulingStateStatus: "open" | "booked" | "cancelled";
        /** @description One attribute of a scorecard template. */
        ScorecardAttribute: {
            /**
             * Format: uuid
             * @description The criterion of the same job it rates, if any.
             */
            criterion_id: string | null;
            /** @description At most 500 characters. */
            description?: string;
            /** Format: uuid */
            id: string;
            /** @description 1 to 120 characters, trimmed. */
            name: string;
        };
        /** @description An attribute interviewers rate. */
        ScorecardAttributeBody: {
            /**
             * Format: uuid
             * @description The criterion of this job the attribute rates, if any.
             */
            criterion_id?: string | null;
            description: string;
            /** Format: uuid */
            id: string;
            name: string;
        };
        /** @description A scorecard attribute as a request gives it. */
        ScorecardAttributeRequest: {
            /**
             * Format: uuid
             * @description `null`, or the ID of a criterion of this job.
             */
            criterion_id?: string | null;
            /** @description At most 500 characters. */
            description?: string;
            /**
             * Format: uuid
             * @description Assigned when missing.
             */
            id?: string | null;
            /** @description 1 to 120 characters after trimming. */
            name: string;
        };
        ScorecardCandidate: {
            full_name: string | null;
            /** Format: uuid */
            id: string;
        };
        /** @description Submitted content is projected for its authenticated export audience. */
        ScorecardExport: {
            omitted_stages: components["schemas"]["ScorecardOmission"][];
            submissions: components["schemas"]["ScorecardExportItem"][];
        };
        ScorecardExportItem: components["schemas"]["VisibleSubmission"] | components["schemas"]["ExportedSubmission"];
        ScorecardJob: {
            /** Format: uuid */
            id: string;
            title: string;
        };
        ScorecardOmission: {
            reason: string;
            /** Format: uuid */
            stage_id: string;
        };
        ScorecardRating: {
            /** Format: uuid */
            attribute_id: string;
            note?: string | null;
            rating?: null | components["schemas"]["ScorecardRecommendation"];
        };
        /** @enum {string} */
        ScorecardRecommendation: "strong_no" | "no" | "yes" | "strong_yes";
        ScorecardRequest: {
            /** Format: uuid */
            application_id: string;
            candidate: components["schemas"]["ScorecardCandidate"];
            /** Format: uuid */
            id: string;
            job: components["schemas"]["ScorecardJob"];
            /** Format: date-time */
            requested_at: string;
            stage: components["schemas"]["RequestStage"];
            status: components["schemas"]["ScorecardStatus"];
            /** Format: date-time */
            submitted_at: string | null;
        };
        ScorecardRequestPage: {
            items: components["schemas"]["ScorecardRequest"][];
            next_cursor: string | null;
        };
        /** @enum {string} */
        ScorecardStatus: "requested" | "submitted";
        /** @description The attributes interviewers rate. */
        ScorecardTemplateBody: {
            attributes: components["schemas"]["ScorecardAttributeBody"][];
        };
        /** @description The scorecard template: at most 20 attributes. */
        ScorecardTemplateRequest: {
            attributes?: components["schemas"]["ScorecardAttributeRequest"][];
        };
        /** @description A user or an API key. */
        ScreeningActor: {
            /** Format: uuid */
            id: string;
            /** @description `user` or `api_key`. */
            kind: string;
        };
        ScreeningAudio: {
            /** Format: int64 */
            bytes: number;
            /** Format: int32 */
            seconds: number;
        };
        /** @description One channel of the job's Country Pack, and why it cannot be used when it cannot. */
        ScreeningChannel: {
            available: boolean;
            /** @description `whatsapp`, `sms`, or `email`. */
            channel: string;
            /** @description `not_configured`, `no_address`, `suppressed`, `address_busy`, or `unavailable`. */
            reason?: string | null;
        };
        ScreeningChannelList: {
            /** @description In the Country Pack's order. */
            items: components["schemas"]["ScreeningChannel"][];
        };
        ScreeningConfirmation: {
            /** Format: date-time */
            at: string;
            by: components["schemas"]["ScreeningActor"];
        };
        /** @description What a good answer contains. */
        ScreeningCriterionBody: {
            /** Format: uuid */
            id: string;
            text: string;
        };
        /** @description A criterion as a request gives it. */
        ScreeningCriterionRequest: {
            /**
             * Format: uuid
             * @description Absent for a new criterion: the server assigns one.
             */
            id?: string | null;
            /** @description What a good answer contains, 1 to 200 characters. */
            text: string;
        };
        /** @description A notice on the candidate's screening page. */
        ScreeningPageNotice: {
            /** @description `privacy`, `ai_scoring`, or `interview_recording`. */
            kind: string;
            /** @description Markdown, in the session's locale. */
            text: string;
            /** Format: int32 */
            version: number;
        };
        /** @description One screening question. */
        ScreeningQuestionBody: {
            criteria: components["schemas"]["ScreeningCriterionBody"][];
            /** @description The probe sent when the answer is vague; `null` means the pack's default probe. */
            follow_up?: string | null;
            /** Format: uuid */
            id: string;
            text: string;
        };
        /** @description A question as a request gives it. */
        ScreeningQuestionRequest: {
            /** @description 1 to 5 criteria. */
            criteria: components["schemas"]["ScreeningCriterionRequest"][];
            /** @description 1 to 300 characters; `null` or absent for the pack's default probe. */
            follow_up?: string | null;
            /**
             * Format: uuid
             * @description Absent for a new question: the server assigns one.
             */
            id?: string | null;
            /** @description 1 to 500 characters. */
            text: string;
        };
        /** @description A job's screening questions. */
        ScreeningQuestionSetBody: {
            /**
             * @description The legal guardrail's findings on the stored questions, computed on every read with the
             *     rules of the running build. A stored set has no `block` finding when it was written; a
             *     later rule release can add one.
             */
            compliance: components["schemas"]["ComplianceBody"];
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            id: string;
            /** Format: uuid */
            job_id: string;
            questions: components["schemas"]["ScreeningQuestionBody"][];
            /** Format: date-time */
            updated_at: string;
        };
        /** @description The score of one question's answer. */
        ScreeningScore: {
            criteria_results: Record<string, never>[];
            reason?: string | null;
            /** Format: int32 */
            score?: number | null;
            sender_unverified: boolean;
            status: string;
            vague: boolean;
        };
        ScreeningSessionBody: components["schemas"]["ScreeningSessionSummary"] & {
            questions: components["schemas"]["ScreeningSessionQuestion"][];
            timeline: components["schemas"]["ScreeningTimelineEntry"][];
        };
        ScreeningSessionCriterion: {
            /** Format: uuid */
            id: string;
            text: string;
        };
        ScreeningSessionList: {
            /** @description Newest first. */
            items: components["schemas"]["ScreeningSessionSummary"][];
        };
        /** @description A question as it was at the start. */
        ScreeningSessionQuestion: {
            criteria: components["schemas"]["ScreeningSessionCriterion"][];
            follow_up?: string | null;
            /** Format: uuid */
            id: string;
            score?: null | components["schemas"]["ScreeningScore"];
            text: string;
        };
        ScreeningSessionSummary: {
            /** @description `granted`, `declined`, or `pending`. */
            ai_review: string;
            ai_review_refusal?: string | null;
            /** Format: uuid */
            application_id: string;
            /** Format: uuid */
            candidate_id: string;
            channel: string;
            end_reason?: string | null;
            /** Format: date-time */
            ended_at?: string | null;
            /** Format: uuid */
            id: string;
            locale: string;
            /**
             * Format: int32
             * @description Null until a question is scored. Advisory.
             */
            overall_score?: number | null;
            overall_score_sender_unverified: boolean;
            recipient_confirmed?: null | components["schemas"]["ScreeningConfirmation"];
            /** @description The recipient's contact was corrected: every content field is null. */
            recipient_unverified: boolean;
            /** Format: date-time */
            started_at: string;
            started_by: components["schemas"]["ScreeningActor"];
            status: string;
        };
        /** @description `409` of a start: no channel, an open session, or no configuration. */
        ScreeningStartConflict: components["schemas"]["ProblemDetails"] & {
            /** @description The reason per kind tried, only on `messaging-channel-unavailable`. */
            channels?: components["schemas"]["ScreeningChannel"][];
            /**
             * Format: uuid
             * @description The open session, only on `screening-session-active`.
             */
            session_id?: string;
        };
        ScreeningTimelineEntry: {
            /** Format: date-time */
            at: string;
            audio?: null | components["schemas"]["ScreeningAudio"];
            /** @description Null for candidate text the caller may not see, and when `recipient_unverified`. */
            body?: string | null;
            content_kind: string;
            delivery_status?: string | null;
            direction: string;
            /** Format: uuid */
            id: string;
            outcome_code?: string | null;
            /** Format: uuid */
            question_id?: string | null;
            role: string;
            sender_unverified: boolean;
            template?: {
                [key: string]: unknown;
            } | null;
            transcript?: string | null;
            transcript_status?: string | null;
            /** Format: int32 */
            turn: number;
        };
        SearchInterpretation: {
            filter: components["schemas"]["StructuredSearchFilter"];
            notes: components["schemas"]["TalentSearchNote"][];
            semantic_text: string;
            /** @description The parts of the query that no member holds. */
            unparsed: string[];
        };
        SelectResumeDocument: {
            /** Format: uuid */
            document_id: string;
        };
        /** @description The body of a send and of a resend. */
        SendOfferRequest: {
            /**
             * Format: int32
             * @description The answer window from now. The offer's own when absent.
             */
            expires_in_days?: number | null;
        };
        /** @description The identity statement of the user who checked the person and their phone. */
        SendRecoveryCode: {
            /** @description Must be `true`: the user checked the person's identity. */
            identity_checked: boolean;
            /** @description Must be `true`: the user checked that the person holds the candidate's current phone. */
            phone_checked: boolean;
            /**
             * Format: int32
             * @description The `phone_revision` the user saw on the candidate page.
             */
            phone_revision: number;
            /**
             * Format: date
             * @description The day the person was checked, from the candidate's creation through today.
             */
            received_on: string;
            /**
             * @description `in_person`, `phone_call`, `letter`, or `other`.
             * @example phone_call
             */
            received_via: string;
        };
        /** @description What the inbound relay reported about a message. */
        SenderAuthentication: {
            authserv_id: string;
            dmarc: components["schemas"]["DmarcResult"];
            /** @description The domain of the sender's address. Null for a viewer who does not see candidate PII. */
            header_from_domain: string | null;
        };
        SeniorityLevelYears: {
            level: components["schemas"]["MatchSeniorityLevel"];
            /** Format: int32 */
            min_years: number;
        };
        /** @description One week of a series. */
        SeriesPoint: {
            /** @description The period holds only a part of the week. */
            partial: boolean;
            /** Format: int64 */
            value: number;
            /** @description The Monday of the ISO week. */
            week_start: string;
        };
        /** @description A new daily ceiling. */
        SetDailyCeiling: {
            /**
             * Format: int64
             * @description 40 to 10,000 billable messages per UTC day.
             */
            daily_ceiling: number;
        };
        /**
         * @description How serious a finding is: `block` stops submission and approval; `warn` is shown to the
         *     approver.
         * @enum {string}
         */
        SeverityName: "block" | "warn";
        ShareOfferRequest: {
            contact?: null | components["schemas"]["OfferDispatchContact"];
            /** Format: int32 */
            expires_in_days?: number | null;
        };
        /** @description The only response that shows a link to a staff user. It is never stored. */
        SharedOffer: {
            offer: components["schemas"]["Offer"];
            url: string;
        };
        /** @description Sign-in credentials. */
        SignInRequest: {
            /** @description Compared case-insensitively after trimming. */
            email: string;
            /** @description The organization's slug, as the user types it. */
            organization_slug: string;
            /** @description Not trimmed. */
            password: string;
        };
        SimilarityBounds: {
            /** Format: double */
            ceiling: number;
            /** Format: double */
            floor: number;
        };
        SkillWindowBody: {
            end: string | null;
            start: string;
        };
        SsoAuthorization: {
            authorization_url: string;
        };
        /** @description An organization's OIDC provider configuration without its client secret. */
        SsoConfiguration: {
            allowed_email_domains: string[];
            client_id: string;
            client_secret_set: boolean;
            enabled: boolean;
            issuer: string;
            redirect_uri: string;
            /** Format: date-time */
            updated_at: string;
            /** Format: uuid */
            updated_by: string;
            /** @description Opaque. Send it back as `expected_version` to save over this state only. */
            version: string;
        };
        /**
         * @description Names the open export request this export completes, and the share whose holder staff
         *     identified.
         */
        StaffExportRequest: {
            /**
             * Format: uuid
             * @description A request of this candidate that is `open`: staff recorded it, or an identity check
             *     released it. Without it, the export is stored as a new completed request.
             */
            privacy_request_id?: string;
            /**
             * Format: uuid
             * @description A share grant of this candidate, issued under the contact they have now. The export then
             *     lists the answers and signature evidence given through that share; without it, none that
             *     was given through any share.
             */
            share_grant_id?: string;
        };
        StageEntryAutomation: {
            body: string;
            /** Format: uuid */
            id: string;
            subject: string;
            /** @enum {string} */
            type: "send_candidate_email";
        } | {
            /** Format: uuid */
            id: string;
            message?: string;
            /** @enum {string} */
            type: "notify_users";
            user_ids: string[];
        };
        /** @description Omit the ID to let the server allocate it. */
        StageEntryAutomationInput: {
            body: string;
            /** Format: uuid */
            id?: string;
            subject: string;
            /** @enum {string} */
            type: "send_candidate_email";
        } | {
            /** Format: uuid */
            id?: string;
            message?: string;
            /** @enum {string} */
            type: "notify_users";
            user_ids: string[];
        };
        StageScorecardTemplate: {
            attributes: components["schemas"]["ScorecardAttribute"][];
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            id: string;
            /** Format: uuid */
            stage_id: string;
            /** Format: date-time */
            updated_at: string;
        };
        StageScorecards: {
            locked: boolean;
            panel: components["schemas"]["PanelMember"][];
            /** Format: uuid */
            stage_id: string;
            submissions: components["schemas"]["VisibleSubmission"][];
            template: null | components["schemas"]["StageScorecardTemplate"];
        };
        StageTemplateInput: {
            attributes: components["schemas"]["ScorecardAttributeRequest"][];
        };
        StalePipelineApplication: {
            /** Format: uuid */
            application_id: string;
            /** Format: uuid */
            current_stage_id: string;
            /** Format: int64 */
            revision: number;
        };
        StartScreening: {
            /** @description Absent: the first channel of the pack that can be used. */
            channel?: string | null;
            /** @description Required `true` for `whatsapp` and `sms`. */
            contact_attestation?: boolean | null;
        };
        StartSso: {
            email: string;
            organization_slug: string;
            /** @description A path on this API's public origin. Defaults to `/`. */
            redirect?: string | null;
        };
        StructuredSearchFilter: {
            compensation?: null | components["schemas"]["TalentCompensationFilter"];
            contract_types?: string[];
            experience?: null | components["schemas"]["TalentExperienceFilter"];
            location?: null | components["schemas"]["TalentLocationFilter"];
            skills?: components["schemas"]["TalentSkillChip"][];
        };
        SubmissionErasureRequest: {
            email: string;
            /** @description Must be true: the user checked the person's identity. */
            identity_checked: boolean;
        };
        SubmissionErasureResult: {
            /** Format: int64 */
            deleted: number;
        };
        SubmissionInput: {
            notes?: string | null;
            ratings: components["schemas"]["ScorecardRating"][];
            recommendation: components["schemas"]["ScorecardRecommendation"];
        };
        SubmittedKnockoutAnswer: {
            answer: components["schemas"]["KnockoutAnswerValue"];
            question: string;
        };
        /**
         * @description The principal of the latest submission. For an API key, `created_by` is the key's creating
         *     user, who counts as the submitter for the separation of duties.
         */
        Submitter: {
            /** Format: uuid */
            id: string;
            /** @enum {string} */
            kind: "user";
        } | {
            /** Format: uuid */
            created_by: string;
            /** Format: uuid */
            id: string;
            /** @enum {string} */
            kind: "api_key";
        };
        TalentCompensationFilter: {
            currency: string;
            /**
             * Format: int64
             * @description Minor units of `currency`.
             */
            max_cents: number;
            period: components["schemas"]["SalaryPeriodName"];
        };
        TalentDistance: {
            unit: components["schemas"]["DistanceUnit"];
            /**
             * Format: double
             * @description One decimal.
             */
            value: number;
        };
        TalentExperienceFilter: {
            /** Format: int32 */
            max_years?: number | null;
            /** Format: int32 */
            min_years?: number | null;
        };
        /** @enum {string} */
        TalentKeyKind: "email" | "phone" | "tax_id" | "linkedin_url";
        TalentKeyLookup: {
            key: string;
        };
        TalentKeyLookupResult: {
            items: components["schemas"]["TalentKeyMatch"][];
            /** @description The kinds the text reads as. It says nothing about any candidate. */
            key_kinds: components["schemas"]["TalentKeyKind"][];
        };
        TalentKeyMatch: {
            candidate: components["schemas"]["CandidateContact"];
            key: components["schemas"]["TalentKeyKind"];
        };
        TalentLocationFilter: {
            country_code: string;
            postal_code?: string | null;
            /**
             * Format: int32
             * @description In the unit's distance unit. Only with a postal code.
             */
            radius?: number | null;
        };
        TalentMatchedSkill: {
            /** @description The search's skill chip, or the job's criterion. */
            chip: string;
            /** @description A month, `YYYY-MM`. */
            last_used: string | null;
            skill: string;
        };
        /** @enum {string} */
        TalentNoteCode: "contract_type_unknown" | "currency_unknown" | "postal_code_invalid" | "radius_without_postal_code" | "radius_clamped" | "experience_range_invalid" | "number_reference_unknown";
        TalentPosition: {
            /** @description Null while current. */
            end: string | null;
            /** @description A month, `YYYY-MM`. */
            start: string;
            title: string;
        };
        /** @enum {string} */
        TalentPreferenceMatch: "match" | "not_stated";
        TalentPreferences: {
            contract_type: components["schemas"]["TalentPreferenceMatch"];
            pay: components["schemas"]["TalentPreferenceMatch"];
        };
        TalentRediscoveryRun: {
            /** Format: date-time */
            completed_at: string | null;
            /** Format: date-time */
            created_at: string;
            failure_code: null | components["schemas"]["RediscoveryFailureCode"];
            /** Format: uuid */
            id: string;
            semantic: null | components["schemas"]["RediscoverySemanticUse"];
            status: components["schemas"]["RediscoveryRunStatus"];
            trigger: components["schemas"]["RediscoveryTrigger"];
        };
        /** @description A guardrail finding on a search: the members of a job's finding, plus what only a search has. */
        TalentSearchFinding: {
            category: components["schemas"]["RuleCategoryName"];
            /** @description `compliance.<rule_id>`. */
            code: string;
            /** Format: int32 */
            end?: number;
            excerpt?: string;
            /**
             * @description Absent for the findings that follow no single law, such as
             *     `talent_search.experience_cap` and `talent_search.protected_term`, a single word for sex
             *     or age that the search did not rank by.
             */
            legal_reference?: string;
            /** @description Such as `/semantic_text` or `/filter/skills/0/name`. */
            pointer: string;
            rule_id: string;
            severity: components["schemas"]["SeverityName"];
            /** @description The words of a plain-words query that a filter value came from. */
            source_text?: string;
            /**
             * Format: int32
             * @description UTF-16 code unit offset of the match in the submitted text. Absent for a finding on a
             *     filter value.
             */
            start?: number;
        };
        TalentSearchItem: {
            candidate: components["schemas"]["CandidateContact"];
            justification: components["schemas"]["MatchJustification"];
            latest_position: null | components["schemas"]["TalentPosition"];
            /** Format: int32 */
            rank: number;
            /**
             * Format: int64
             * @description The fused score, in units of one billionth.
             */
            rrf: number;
        };
        /** @description A member of the interpretation that the server dropped or changed. */
        TalentSearchNote: {
            code: components["schemas"]["TalentNoteCode"];
            pointer: string;
        };
        TalentSearchRequest: {
            cursor?: string;
            filter: components["schemas"]["StructuredSearchFilter"];
            /**
             * Format: int32
             * @description 25 when absent.
             */
            limit?: number;
            semantic_text: string;
        };
        TalentSearchResult: {
            findings: components["schemas"]["TalentSearchFinding"][];
            items: components["schemas"]["TalentSearchItem"][];
            next_cursor: string | null;
            semantic: components["schemas"]["TalentSemanticUse"];
            /** Format: int32 */
            total: number;
        };
        /** @description The talent pool's ranking settings. Constants, so they link no entry to one search. */
        TalentSearchWeightsBody: {
            /** @description `structured` or `natural`. Absent on a profile embedding's entry. */
            kind?: string;
            /** Format: int32 */
            rrf_k?: number;
        };
        TalentSemanticMatch: {
            /** Format: int32 */
            rank: number;
            /**
             * Format: int32
             * @description Cosine similarity per mille.
             */
            similarity: number;
        };
        /** @enum {string} */
        TalentSemanticUse: "used" | "unavailable" | "not_requested";
        TalentSkillChip: {
            name: string;
        };
        TalentTextMatch: {
            /** Format: int32 */
            rank: number;
        };
        /** @description A kind of tax ID. */
        TaxIdKindInfo: {
            /** @description The stable ID: `ein`, `vat`, `cnpj`, or `tax_id`. */
            id: string;
            /** @description The `en-US` label, such as `EIN`, `VAT number`, or `CNPJ`. */
            label: string;
        };
        /** @description A person tax ID that is on file. The value itself is never stored. */
        TaxIdOnFile: {
            /** @description The kind of the country pack, such as `cpf`. */
            kind: string;
            /** @description Always `true`. */
            on_file: boolean;
        };
        /** @description A tax ID to validate and keep as a keyed digest. */
        TaxIdRequest: {
            /**
             * @description A person tax ID kind of the country pack of the candidate's country (else the unit's),
             *     such as `cpf`.
             */
            kind: string;
            /**
             * @description The number, in any usual spelling. Validated by the pack, checksum included, and never
             *     stored or returned.
             */
            value: string;
        };
        UnconfirmedSubmission: {
            /** Format: date-time */
            created_at: string;
            document: components["schemas"]["UnconfirmedSubmissionDocument"];
            /** Format: uuid */
            id: string;
            job: components["schemas"]["UnconfirmedSubmissionJob"];
            knockout_answers: components["schemas"]["SubmittedKnockoutAnswer"][];
            pending_purposes: components["schemas"]["ApplicationConsentPurpose"][];
            reference: string;
        };
        UnconfirmedSubmissionDocument: {
            content_kind: components["schemas"]["ApplicationFileType"];
            /** @description The submitter's input. Show it as plain text. */
            file_name: string | null;
        };
        UnconfirmedSubmissionJob: {
            /** Format: uuid */
            id: string;
            title: string;
        };
        UnconfirmedSubmissions: {
            items: components["schemas"]["UnconfirmedSubmission"][];
            /** Format: uuid */
            linked_submission_id: string | null;
        };
        UnscoredApplication: {
            /** Format: uuid */
            application_id: string;
            candidate: components["schemas"]["PipelineCandidate"];
            reason: components["schemas"]["FitReason"];
            /** Format: uuid */
            stage_id: string;
        };
        /** @description Changes to a business unit. Every member is optional; a missing member keeps its value. */
        UpdateBusinessUnit: {
            /** @description Replaces the whole branding object. */
            branding_config?: components["schemas"]["BrandingConfigBody"];
            /**
             * @description Changing the country re-validates the tax ID under the new country; it does not change
             *     the currency or the distance unit.
             */
            country_code?: string;
            currency_code?: string;
            distance_unit?: components["schemas"]["DistanceUnitName"];
            /** @description Setting `false` while the unit has `client_reviewer` members is `409 conflict`. */
            is_external_client?: boolean;
            name?: string;
            /** @description The controller's privacy contact shown in notices; stored lowercased. `null` removes it. */
            privacy_contact_email?: string | null;
            /**
             * Format: int32
             * @description The unit's retention after a candidate's last activity, in days, inside the retention
             *     bounds of the unit's Country Pack (`422 retention_days.out_of_range` outside them).
             *     `null` returns to the pack default. A change recomputes the retention date of the unit's
             *     candidates and is recorded as `business_unit.retention_changed`.
             */
            retention_days?: number | null;
            /** @description `null` removes the tax ID. */
            tax_id?: string | null;
        };
        /**
         * @description Changes to a candidate. Every member is optional; a missing member keeps its value, and
         *     `null` clears a key while another remains (`422 candidate.identity_required` otherwise).
         */
        UpdateCandidate: {
            /** @description `null` removes the country of residence. */
            country_code?: string | null;
            /** @description `null` removes the email. */
            email?: string | null;
            full_name?: string;
            /**
             * @description Replaces both preferences; a `null` `desired_pay` clears the pay. A missing member keeps
             *     what is on file.
             */
            job_preferences?: components["schemas"]["JobPreferences"];
            /** @description `null` removes the profile URL. */
            linkedin_url?: string | null;
            locale?: components["schemas"]["CandidateLocale"];
            /** @description `null` removes the phone. */
            phone?: string | null;
            /** @description The country a national `phone` of this request is read in. Not stored. */
            phone_country_code?: string;
            /** @description `null` removes the postal code. A missing member keeps the one on file. */
            postal_code?: string | null;
            tax_id?: null | components["schemas"]["TaxIdRequest"];
        };
        UpdateCareerSiteSettings: {
            /** @description The slug is unique per organization. The value `jobs` is reserved. */
            career_site_slug: string;
        };
        UpdateConfirmationEmails: {
            /** Format: int32 */
            daily_ceiling: number;
        };
        /**
         * @description Changes to a draft job's content. Every member is optional; a missing member keeps its value.
         *     The fields are those of `createJob`, without `openings`.
         */
        UpdateJob: {
            autopilot_mode?: string;
            /** @description `null` removes the contract type. */
            contract_type?: string | null;
            currency?: string;
            /** @description `null` clears the department. */
            department?: string | null;
            description?: string;
            /** @description Replaces every question. */
            knockout_questions?: components["schemas"]["KnockoutQuestionRequest"][];
            language?: components["schemas"]["JobLanguageName"];
            location_city?: string | null;
            /**
             * @description A change keeps the contract type and the subdivision only if they belong to the new
             *     country, unless the same request changes them too.
             */
            location_country_code?: string;
            /** @description `null` clears the postal code. */
            location_postal_code?: string | null;
            location_subdivision_code?: string | null;
            /** @description Replaces every criterion. */
            requirements_json?: components["schemas"]["RequirementsRequest"];
            /** Format: int64 */
            salary_max_cents?: number | null;
            /**
             * Format: int64
             * @description `null` on both bounds (and the period) removes the salary.
             */
            salary_min_cents?: number | null;
            salary_period?: null | components["schemas"]["SalaryPeriodName"];
            /** @description Replaces every attribute. */
            scorecard_template?: components["schemas"]["ScorecardTemplateRequest"];
            title?: string;
            workplace_type?: components["schemas"]["WorkplaceTypeName"];
        };
        /**
         * @description A change to an account: each field of the creation except `kind`, all optional. A secret that is omitted
         *     keeps the stored one.
         */
        UpdateMessagingAccount: {
            access_secret?: string | null;
            display_name?: string | null;
            provider_account_id?: string | null;
            sender_id?: string | null;
            templates?: null | components["schemas"]["MessagingTemplates"];
            webhook_secret?: string | null;
        };
        /** @description The fields of the organization that may change. The slug never changes. */
        UpdateOrganization: {
            /** @description 1 to 120 characters after trimming. */
            name: string;
        };
        UpdatePipelineStage: {
            /**
             * Format: uuid
             * @description Omit to keep the position. Null moves the stage first.
             */
            after_stage_id?: string | null;
            entry_automations?: components["schemas"]["StageEntryAutomationInput"][];
            /** @description Compare the saved automations under the stage-write lock before replacing them. */
            expected_entry_automations?: components["schemas"]["StageEntryAutomation"][];
            /** @description Omit to keep the name. Null restores the translated name of a default stage. */
            name?: string | null;
        };
        /** @description Changes to a user. A missing member keeps its value. */
        UpdateUser: {
            /** @description 1 to 120 characters after trimming. */
            display_name?: string;
            /**
             * @description The `access_version` the caller saw. When the user's stored access has another version,
             *     the answer is `409 user-access-changed` and nothing changes, also when the requested
             *     role is already stored.
             */
            expected_access_version?: string;
            /**
             * @description Making or changing an owner needs `owners.manage`. Promoting a member to `admin` or
             *     `owner` removes their memberships.
             */
            org_role?: components["schemas"]["OrgRoleName"];
        };
        /** @description Any of the members; an absent one stays as it is. */
        UpdateWebhookEndpoint: {
            /** @description `null` clears it. */
            description?: string | null;
            enabled?: boolean | null;
            events?: string[] | null;
            url?: string | null;
        };
        /** @description A user of the caller's organization. */
        UserBody: {
            /**
             * @description The version of the stored organization role and memberships. Send it back as
             *     `expected_access_version` to refuse a change made since this read. Opaque. `null` for a
             *     caller without `users.manage`.
             */
            access_version?: string | null;
            /** Format: date-time */
            created_at: string;
            display_name: string;
            email: string;
            /** Format: uuid */
            id: string;
            /** Format: date-time */
            last_sign_in_at?: string | null;
            /**
             * @description The user's memberships in the business units the caller can read. Empty for owners and
             *     admins, who act in every unit.
             */
            memberships: components["schemas"]["MembershipBody"][];
            org_role: components["schemas"]["OrgRoleName"];
            status: components["schemas"]["UserStatusName"];
        };
        /** @description Users of the caller's organization. */
        UserList: {
            /** @description By name. */
            users: components["schemas"]["UserBody"][];
        };
        /**
         * @description A user's status.
         * @enum {string}
         */
        UserStatusName: "active" | "deactivated";
        VerifyOfferProof: {
            code: string;
        };
        /** @description Submitted content can be constructed only after the blind rule permits its reader. */
        VisibleSubmission: {
            /** Format: uuid */
            application_id: string;
            /** Format: uuid */
            id: string;
            interviewer: components["schemas"]["PanelUser"];
            notes: string | null;
            ratings: components["schemas"]["ScorecardRating"][];
            recommendation: components["schemas"]["ScorecardRecommendation"];
            /** Format: uuid */
            stage_id: string;
            /** Format: date-time */
            submitted_at: string;
            template_snapshot: components["schemas"]["ScorecardAttribute"][];
        };
        WebhookDelivery: {
            /** Format: int32 */
            attempts: number;
            event: components["schemas"]["WebhookDeliveryEvent"];
            /** Format: uuid */
            id: string;
            /** Format: date-time */
            last_attempt_at?: string | null;
            /** @description `timeout`, `connect`, `dns`, `blocked_address`, `tls`, `redirect`, or `http_status`. */
            last_error?: string | null;
            /** Format: int32 */
            last_status_code?: number | null;
            /** Format: date-time */
            next_attempt_at?: string | null;
            /** Format: uuid */
            redelivery_of?: string | null;
            /** @description `pending`, `succeeded`, `failed`, or `cancelled`. */
            status: string;
            /** Format: date-time */
            succeeded_at?: string | null;
        };
        WebhookDeliveryAccepted: {
            /** Format: uuid */
            delivery_id: string;
        };
        WebhookDeliveryEvent: {
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            id: string;
            type: string;
        };
        WebhookDeliveryList: {
            items: components["schemas"]["WebhookDelivery"][];
            /** @description Pass it as `cursor` for the next page; `null` on the last page. */
            next_cursor?: string | null;
        };
        /** @description A webhook endpoint. Never its secret. */
        WebhookEndpoint: {
            /** Format: date-time */
            created_at: string;
            description?: string | null;
            enabled: boolean;
            /** @description `job.approval_requested`, `shortlist.ready_for_review`, or `offer.approval_requested`. */
            events: string[];
            /** Format: uuid */
            id: string;
            /** Format: date-time */
            secret_rotated_at: string;
            /** Format: date-time */
            updated_at: string;
            url: string;
        };
        WebhookEndpointList: {
            items: components["schemas"]["WebhookEndpoint"][];
        };
        /** @description An endpoint with its new signing secret. */
        WebhookEndpointWithSecret: components["schemas"]["WebhookEndpoint"] & {
            /** @description The signing secret. It is not returned again. */
            secret: string;
        };
        /** @description One criterion of an evaluation and its relative weight. */
        WeightedCriterionBody: {
            /**
             * Format: uuid
             * @description The criterion's ID on an entry that records it by ID; null on one that recorded only a
             *     name.
             */
            criterion_id?: string | null;
            /** @description The job's name for the criterion. The ID once the evaluation was erased. */
            name: string;
            /** Format: int32 */
            weight: number;
        };
        /** @description The criteria and weights an evaluation used. They describe the job, not the person. */
        WeightsBody: {
            criteria: components["schemas"]["WeightedCriterionBody"][];
            /** @description The ranking settings of a talent pool entry. */
            talent_search?: components["schemas"]["TalentSearchWeightsBody"];
        };
        /** @description One widget of a dashboard, identified by a stable `key` the frontend translates. */
        Widget: {
            /** Format: int64 */
            denominator?: number | null;
            key: string;
            /** @enum {string} */
            kind: "kpi";
            /** Format: int64 */
            numerator?: number | null;
            unit: components["schemas"]["MeasureUnit"];
            value: components["schemas"]["MetricValue"];
        } | {
            /** Format: int64 */
            count: number;
            key: string;
            /** @enum {string} */
            kind: "duration";
            mean?: null | components["schemas"]["Decimal2"];
            median?: null | components["schemas"]["Decimal2"];
            unit: components["schemas"]["MeasureUnit"];
        } | {
            bars: components["schemas"]["FunnelBar"][];
            key: string;
            /** @enum {string} */
            kind: "funnel";
        } | {
            drillable: boolean;
            key: string;
            /** @enum {string} */
            kind: "breakdown";
            rows: components["schemas"]["BreakdownRow"][];
        } | {
            key: string;
            /** @enum {string} */
            kind: "series";
            points: components["schemas"]["SeriesPoint"][];
            unit: components["schemas"]["MeasureUnit"];
        };
        /** @description Withdraw the submission the caller saw. */
        WithdrawRequest: {
            /**
             * Format: uuid
             * @description The pending approval, as `pending_approval.id` of the job names it.
             */
            approval_id: string;
        };
        /**
         * @description Where the work happens.
         * @enum {string}
         */
        WorkplaceTypeName: "onsite" | "hybrid" | "remote";
    };
    responses: never;
    parameters: never;
    requestBodies: never;
    headers: never;
    pathItems: never;
}
export type $defs = Record<string, never>;
export interface operations {
    getLiveness: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The process is up. No dependency is checked. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Liveness"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    mcp: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["JsonRpcMessage"];
            };
        };
        responses: {
            /** @description The JSON-RPC response. A tool's failure is a result with `isError`. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonRpcResponse"];
                };
            };
            /** @description A notification or a response of the client was accepted. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description MCP Protocol Version: the `MCP-Protocol-Version` header names an unsupported version. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no valid MCP key or session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Scope Required: an API key without `mcp:invoke`; or CSRF Rejected: `Origin` is not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Acceptable: `Accept` does not allow `application/json`. */
            406: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Payload Too Large: the body is over 1 MiB. */
            413: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unsupported Media Type: the body is not `application/json`. */
            415: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited: too many tool calls. */
            429: {
                headers: {
                    /** @description Seconds until the next call. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getOpenApiDocument: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description This OpenAPI 3.1 document. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": Record<string, never>;
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getReadiness: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The database answers, every embedded migration is applied, and the object store (when configured) is reachable. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Readiness"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Ready: a check failed. `checks` lists each check's result, never its cause. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listAiAuditLogs: {
        parameters: {
            query?: {
                /** @description Only entries about this candidate. */
                candidate_id?: string;
                /** @description Only entries about candidates of this business unit. */
                business_unit_id?: string;
                /** @description The `next_cursor` of the previous page. */
                cursor?: string;
                /** @description 1 to 100. Default 50. */
                limit?: number;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A page of the organization's AI audit log. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AiAuditLogList"];
                };
            };
            /** @description Malformed Request: a query parameter has the wrong type, `limit` is outside 1 to 100, or `cursor` is not one this API returned. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `privacy.read`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    verifyAiAuditLogs: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The verification ran; `verified` says whether the chain checks out. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AiAuditChainVerification"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `privacy.manage` (every API key), or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited: the organization ran 5 verifications this hour. */
            429: {
                headers: {
                    /** @description Seconds until the limit resets. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getAnalyticsDashboard: {
        parameters: {
            query?: {
                /** @description First day of the period (UTC). Default: 89 days before `to`. */
                from?: string;
                /** @description Last day of the period (UTC). Default: today. */
                to?: string;
                /** @description Repeatable. Default: every unit where the caller holds analytics.read. Ignored by talent_privacy. */
                business_unit_id?: string[];
                /** @description jobs_funnel only: show this job's funnel. */
                job_id?: string;
            };
            header?: never;
            path: {
                /** @description executive, jobs_funnel, sourcing, or talent_privacy */
                dashboard: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The dashboard. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AnalyticsDashboard"];
                };
            };
            /** @description Malformed query. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unknown dashboard, or a unit or job outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description analytics-period-invalid. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The data could not be read in time; retry. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getAnalyticsDrilldown: {
        parameters: {
            query: {
                /** @description executive, jobs_funnel, or sourcing */
                dashboard: string;
                /** @description The widget's key. */
                widget: string;
                /** @description The bar's or row's key. */
                bar: string;
                /** @description A funnel: reached (default), moved_on, or did_not_move_on. A breakdown: applications, reached_interview, or hires. */
                measure?: string;
                from?: string;
                to?: string;
                /** @description Repeatable. */
                business_unit_id?: string[];
                /** @description jobs_funnel only. */
                job_id?: string;
                cursor?: string;
                /** @description 1 to 100, default 50. */
                limit?: number;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A page of the list. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AnalyticsDrilldown"];
                };
            };
            /** @description Malformed query or cursor, or a widget or bar that is not drillable. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A unit or job outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description analytics-period-invalid, or an invalid limit. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The data could not be read in time; retry. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listApiKeys: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The organization's keys, without their secrets. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ApiKeyList"];
                };
            };
            /** @description Unauthenticated: no live user session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `api_keys.manage`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createApiKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateApiKey"];
            };
        };
        responses: {
            /** @description Created. The only response that carries the full key. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CreatedApiKey"];
                };
            };
            /** @description Unauthenticated: no live user session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `api_keys.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: the grant's business unit is not in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: a key that is not revoked already has this name. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `name.invalid_length`, `name.control_characters`, `grant.business_unit_id.not_allowed`, `grant.business_unit_id.required`, `grant.archived_unit`, `expires_at.invalid`, `expires_at.in_past`; or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A database lock wait timed out. Retry the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    revokeApiKey: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The key's ID (not its key ID). */
                api_key_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Revoked, now or before. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated: no live user session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `api_keys.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no key with this ID in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A database lock wait timed out. Retry the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listAuditLogs: {
        parameters: {
            query?: {
                /** @description Only rows about subjects of this kind, such as `candidate`. */
                subject_kind?: string;
                /** @description Only rows about this subject. */
                subject_id?: string;
                /** @description Only rows of this action, such as `consent.granted`. */
                action?: string;
                /** @description The `next_cursor` of the previous page. */
                cursor?: string;
                /** @description 1 to 100. Default 50. */
                limit?: number;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A page of the organization's trail. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AuditLogList"];
                };
            };
            /** @description Malformed Request: a query parameter has the wrong type, `limit` is outside 1 to 100, `action` is not an action of the trail, or `cursor` is not one this API returned. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `privacy.read`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    requestPasswordReset: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PasswordResetRequest"];
            };
        };
        responses: {
            /** @description Accepted. The same empty response whether or not the account exists. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Code: `email.invalid`; or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited: too many reset requests from this address (20 per hour). */
            429: {
                headers: {
                    /** @description Seconds until the limit resets. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    confirmPasswordReset: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PasswordResetConfirmation"];
            };
        };
        responses: {
            /** @description The password is set and every session of the user has ended. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Invalid Token: the link is unknown, expired, used, or replaced by a newer one; it ended when another link confirmed a reset or the signed-in user changed the password; or its user is deactivated. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. Nothing changes and the link still works. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `new_password.too_short`, `new_password.too_long`, `new_password.equals_email`; or a field is missing, unknown, or of the wrong type. The link still works. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createSession: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SignInRequest"];
            };
        };
        responses: {
            /** @description Signed in. The session cookie is set. */
            200: {
                headers: {
                    /** @description The `__Host-talvoro_session` cookie. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Me"];
                };
            };
            /** @description Invalid Credentials: the organization, email, or password is incorrect, or the user is deactivated. One body for every cause. Or Unauthenticated: the request carries an `Authorization` header, so it sets no session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: a field is missing or has the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited: too many failed sign-ins for this organization and email, or from this address. The password was not checked. */
            429: {
                headers: {
                    /** @description Seconds until the limit resets. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    deleteCurrentSession: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Signed out, or there was no session. The cookie is cleared. */
            204: {
                headers: {
                    /** @description Clears the `__Host-talvoro_session` cookie. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated: the request carries an `Authorization` header. A request with an API key never ends or clears a session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. The session is kept. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    finishSso: {
        parameters: {
            query?: {
                state?: string;
                code?: string;
                error?: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Redirects to the sign-in destination or a sign-in result. Always clears the OIDC flow cookie. */
            303: {
                headers: {
                    /** @description A same-origin redirect path. */
                    Location?: string;
                    /** @description Clears the flow cookie and sets a session cookie on success. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Enterprise Feature: OIDC single sign-on requires Enterprise. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    startSso: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["StartSso"];
            };
        };
        responses: {
            /** @description The browser must visit the authorization URL. */
            200: {
                headers: {
                    /** @description The short-lived OIDC flow cookie. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SsoAuthorization"];
                };
            };
            /** @description SSO Not Available for this organization and email domain. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected or Enterprise Feature. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The sign-in input is invalid. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Too many sign-in failures for this IP address. */
            429: {
                headers: {
                    /** @description Seconds until the limit resets. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description SSO Provider Unavailable. */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listBusinessUnits: {
        parameters: {
            query?: {
                /** @description Include archived units. Needs `business_units.manage`. */
                include_archived?: boolean;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The business units the caller can read. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BusinessUnitList"];
                };
            };
            /** @description Malformed Request: a query parameter has the wrong type. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: `include_archived=true` without `business_units.manage`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createBusinessUnit: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateBusinessUnit"];
            };
        };
        responses: {
            /** @description The new business unit. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BusinessUnitBody"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `business_units.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: another active business unit has this name. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `name.invalid_length`, `country_code.unknown`, `currency_code.unknown`, `tax_id.unsupported_kind`, `tax_id.invalid_format`, `tax_id.invalid_checksum`, `tax_id.invalid_value`, `branding_config.display_name.invalid_length`, `branding_config.accent_color.invalid_format`; or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getBusinessUnit: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The business unit. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BusinessUnitBody"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read this unit. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateBusinessUnit: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateBusinessUnit"];
            };
        };
        responses: {
            /** @description The business unit after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BusinessUnitBody"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `business_units.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: another active business unit has this name, or `is_external_client` becomes `false` while the unit has `client_reviewer` members. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed, with the codes of `createBusinessUnit`, `privacy_contact_email.invalid`, and `retention_days.out_of_range` (outside the retention bounds of the unit's Country Pack). A country change re-validates the stored tax ID and the stored retention setting. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getPipelineApplication: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineApplication"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getApplicationFit: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["FitEvaluation"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    evaluateApplicationFit: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Queued. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Consent-required. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    movePipelineApplication: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MovePipelineApplication"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineApplication"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description stage-conflict with current_stage_id, or pipeline-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["PipelineMoveConflict"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The target belongs to a different job or equals the source stage, or gate-required: an API key named a rejected or hired stage. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listApplicationOffers: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OfferList"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["OfferFields"];
            };
        };
        responses: {
            /** @description Created. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-exists (with offer_id), job-state-conflict, or offer-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["OfferProblem"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid fields. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    selectResumeDocument: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SelectResumeDocument"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineApplication"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not an eligible resume of the candidate. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getApplicationScorecards: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Scorecards visible to the authenticated staff member under blind review. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ApplicationScorecards"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description No scorecard read permission, or an API key. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The application is outside the scope or the interviewer is on no panel. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A required lock was unavailable; retry. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listScreeningSessions: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The sessions. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ScreeningSessionList"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    startScreening: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["StartScreening"];
            };
        };
        responses: {
            /** @description The started session. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ScreeningSessionBody"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description `messaging-channel-unavailable` (with `channels`), `screening-session-active` (with `session_id`), or `screening-not-configured`. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ScreeningStartConflict"];
                };
            };
            /** @description Candidate Anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: `channel`, or `/contact_attestation` for `whatsapp` and `sms`. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A database lock wait timed out. Retry the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listScreeningChannels: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The channels, in the Country Pack's order. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ScreeningChannelList"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    setScorecardPanel: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
                stage_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PanelInput"];
            };
        };
        responses: {
            /** @description The panel with status only. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PanelResponse"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Requires applications.manage. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The application or stage is outside the scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description No template, or a new panelist could already read a submitted scorecard. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate was anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid panel. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A required lock was unavailable; retry. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    submitScorecard: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                application_id: string;
                stage_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SubmissionInput"];
            };
        };
        responses: {
            /** @description The saved final scorecard and the unlocked stage. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ApplicationScorecards"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Requires a staff panelist with interviews.feedback.write. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The application is outside the scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A scorecard was already submitted. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate was anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid ratings or notes. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A required lock was unavailable; retry. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    archiveBusinessUnit: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The archived business unit. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BusinessUnitBody"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `business_units.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: it is the organization's last active business unit. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listCandidates: {
        parameters: {
            query?: {
                /** @description The `next_cursor` of the previous page. */
                cursor?: string;
                /** @description 1 to 100. Default 50. */
                limit?: number;
                /** @description Include anonymized candidates. Default `false`. */
                include_anonymized?: boolean;
            };
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A page of the unit's candidates. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateList"];
                };
            };
            /** @description Malformed Request: a query parameter has the wrong type, `limit` is outside 1 to 100, or `cursor` is not one this API returned. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `candidates.read` in it. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createCandidate: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateCandidate"];
            };
        };
        responses: {
            /** @description The new candidate. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateBody"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `candidates.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate Key Held (`candidate-key-held`): another candidate of this unit who is not anonymized holds a key of the request. `conflicts` lists every colliding key the caller may see unmasked, with the holder's `candidate_id`; it is empty when the caller may see none. Nothing changed. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `candidate.identity_required` (no email, phone, tax ID, or LinkedIn profile URL), `full_name.invalid_length`, `full_name.control_characters`, `email.invalid`, `phone.invalid_format`, `phone.country_required`, `phone_country_code.unknown`, `linkedin_url.invalid`, `postal_code.invalid`, `tax_id.unsupported_kind`, `tax_id.invalid_format`, `tax_id.invalid_checksum`, `tax_id.invalid_value`, `country_code.unknown`, `locale.unsupported`, `job_preferences.pay_invalid`, `job_preferences.contract_type_not_in_pack`; or a field is missing, unknown, or of the wrong type. `updateCandidate` also answers `job_preferences.contract_types_too_many`. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getCandidate: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The candidate's ID. */
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The candidate. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateBody"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `candidates.read` in it. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such candidate in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateCandidate: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The candidate's ID. */
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateCandidate"];
            };
        };
        responses: {
            /** @description The candidate after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateBody"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `candidates.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such candidate in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate Key Held (`candidate-key-held`): see `createCandidate`. Nothing changed. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate Anonymized: the candidate's personal data was erased. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed, with the codes of `createCandidate`. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listCandidateApplications: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateApplications"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    recordCandidateConsentWithdrawal: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The candidate's ID. */
                candidate_id: string;
                /** @description The consent purpose: `ai_scoring`, `interview_recording`, or `talent_pool`. */
                purpose: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RecordWithdrawal"];
            };
        };
        responses: {
            /** @description The purpose's state after the withdrawal. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConsentStateBody"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The caller lacks privacy.manage or failed the origin check. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description No such candidate in the business unit, or no such purpose. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate was anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The identity statement is missing, or a date or delivery method is invalid. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listCandidateDocuments: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateDocumentList"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    uploadCandidateDocument: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "multipart/form-data": components["schemas"]["ResumeUpload"];
            };
        };
        responses: {
            /** @description Stored. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateDocumentItem"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Payload too large. */
            413: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unsupported media type. */
            415: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unsupported-file, or an application of another candidate. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    downloadCandidateDocument: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                candidate_id: string;
                document_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A signed URL valid for 5 minutes. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateDocumentDownload"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: object storage is not configured. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    reviewCandidateDocument: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                candidate_id: string;
                document_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ReviewResumeDocument"];
            };
        };
        responses: {
            /** @description Accepted. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateDocumentItem"];
                };
            };
            /** @description Rejected. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict, job-state-conflict, or pipeline-not-ready. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    eraseCandidate: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The candidate's ID. */
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ErasureRequest"];
            };
        };
        responses: {
            /** @description The erasure receipt. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErasureBody"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `privacy.manage` (every API key does); or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit or candidate in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate Anonymized: the candidate's personal data was erased without an erasure request. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: `confirm` is missing or not `true` (`confirm.required`), or a field is unknown. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    exportCandidate: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The candidate's ID. */
                candidate_id: string;
            };
            cookie?: never;
        };
        /** @description Optional: the open request this export completes, and a share grant. */
        requestBody?: {
            content: {
                "application/json": null | components["schemas"]["StaffExportRequest"];
            };
        };
        responses: {
            /** @description The JSON candidate export. */
            200: {
                headers: {
                    /** @description An attachment. */
                    "Content-Disposition"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateExport"];
                };
            };
            /** @description A staff session is required. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Requires privacy.manage and the public Origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The unit or candidate was not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: the named request waits for an identity check or is not an open export of this candidate. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate's personal data has been erased. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: `share_grant_id` is not a share of this candidate under their current contact. Nothing was written. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. For `service-unavailable` the candidate's record stayed locked by another change: nothing was done; retry the request. For `outcome-unknown` the connection was lost while saving: the export may be recorded. Do not repeat the request blindly; read the privacy request register first. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    enrollCandidatePhone: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The candidate's ID. */
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["EnrollPhone"];
            };
        };
        responses: {
            /** @description The candidate, with the phone enrolled. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateBody"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The caller lacks privacy.manage or failed the origin check. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description No such candidate in the business unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Phone Changed: `phone_revision` is no longer the candidate's. Nothing was recorded. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate was anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate holds no phone, a statement is missing, or a date or delivery method is invalid. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    recordCandidatePrivacyNotice: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The candidate's ID. */
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RecordPrivacyNotice"];
            };
        };
        responses: {
            /** @description The candidate with the recorded notice. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateBody"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The caller lacks candidates.manage or failed the origin check. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description No such candidate in the business unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate already received the notice or is not owed one. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate was anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid date or delivery method. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    recordCandidatePrivacyRequest: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The candidate's ID. */
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RecordRequest"];
            };
        };
        responses: {
            /** @description The recorded request. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RequestEntry"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The caller lacks privacy.manage or failed the origin check. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description No such candidate in the business unit, or the evaluation is not the candidate's. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Phone Changed: nothing was recorded; or Conflict: the candidate already has an erasure request. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate was anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A statement, date, kind or text is invalid. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    sendCandidateRecoveryCode: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The candidate's ID. */
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SendRecoveryCode"];
            };
        };
        responses: {
            /** @description Accepted: the code is queued for delivery. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The caller lacks privacy.manage or failed the origin check. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description No such candidate in the business unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Phone Changed (`candidate.phone_changed`): `phone_revision` is no longer the candidate's; or Recovery Unavailable (`recovery-unavailable`): today's recovery allowance or the number's 3 recovery messages of the day are spent. Nothing was recorded. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate was anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate holds no phone, a statement is missing, or a date or delivery method is invalid. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited: the user sent 20 recovery codes in the last hour. */
            429: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listResumeParses: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ResumeParseList"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createResumeParse: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                candidate_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateResumeParse"];
            };
        };
        responses: {
            /** @description A new pending parse, or the newest one when it already waits for consent. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ResumeParseSummary"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A parse of the document is pending. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The document is not eligible. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getResumeParse: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                candidate_id: string;
                parse_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ResumeParse"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getCareerSiteSettings: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CareerSiteSettings"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateCareerSiteSettings: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateCareerSiteSettings"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CareerSiteSettings"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Career-site-conflict or slug already in use. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listCareerSiteRevisions: {
        parameters: {
            query?: {
                cursor?: string;
                limit?: number;
            };
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CareerSiteRevisionPage"];
                };
            };
            /** @description Malformed cursor. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    saveCareerSiteRevision: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SaveCareerSiteRevision"];
            };
        };
        responses: {
            /** @description Created. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CareerSiteRevision"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    generateCareerSiteRevision: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["GenerateCareerSiteRevision"];
            };
        };
        responses: {
            /** @description Created. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CareerSiteRevision"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description AI not configured. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The rendered prompt exceeds the input limit. */
            413: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The gateway rate limit or token budget is exhausted. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Provider or structured output failure. */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getCareerSiteRevision: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                revision_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CareerSiteRevision"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    publishCareerSiteRevision: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                revision_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PublishCareerSiteRevision"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CareerSiteRevision"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Career-site-conflict, with the current revision if the expectation was stale. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["CareerSitePublishConflict"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    receiveInboundEmail: {
        parameters: {
            query?: {
                /** @description The job the address is for. */
                job_id?: string;
            };
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        /** @description The message, at most 25 MiB. */
        requestBody: {
            content: {
                "message/rfc822": string;
            };
        };
        responses: {
            /** @description The earlier result of the same receipt key. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboundEmailResult"];
                };
            };
            /** @description Stored for review. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboundEmailResult"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job-state-conflict, pipeline-not-ready, or a different message under this Message-ID. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Payload too large. */
            413: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unsupported-file or validation-failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listJobs: {
        parameters: {
            query?: {
                /** @description Only jobs in this status. */
                status?: components["schemas"]["JobStatusName"];
                /** @description The `next_cursor` of the previous page. */
                cursor?: string;
                /** @description 1 to 100. Default 50. */
                limit?: number;
            };
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A page of the unit's jobs. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobList"];
                };
            };
            /** @description Malformed Request: a query parameter has the wrong type, `status` is not a job status, `limit` is outside 1 to 100, or `cursor` is not one this API returned. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.read` in it. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateJob"];
            };
        };
        responses: {
            /** @description The new draft job. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `title.invalid_length`, `title.control_characters`, `location_country_code.unknown`, `location_subdivision_code.unknown`, `location_subdivision_code.not_in_country`, `location_city.invalid_length`, `location_city.control_characters`, `postal_code.invalid`, `department.invalid_length`, `department.control_characters`, `contract_type.not_in_pack`, `currency.unknown`, `salary.incomplete`, `salary.out_of_range`, `salary.min_above_max`, `salary_period.required`, `salary_period.without_salary`, `description.too_long`, `description.control_characters`, `requirements.too_many`, `requirements.weights_sum`, `criterion.duplicate_id`, `criterion.name_invalid_length`, `criterion.name_control_characters`, `criterion.description_too_long`, `criterion.description_control_characters`, `criterion.weight_out_of_range`, `knockout_questions.too_many`, `knockout_question.duplicate_id`, `knockout_question.invalid_length`, `knockout_question.control_characters`, `scorecard.too_many`, `scorecard_attribute.duplicate_id`, `scorecard_attribute.name_invalid_length`, `scorecard_attribute.name_control_characters`, `scorecard_attribute.description_too_long`, `scorecard_attribute.description_control_characters`, `scorecard_attribute.unknown_criterion`, `autopilot_mode.unavailable`, `openings.count`, `opening.target_start_date_invalid`, `opening.unknown_id`; or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The job. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.read` in it. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateJob"];
            };
        };
        responses: {
            /** @description The job after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job is not a draft. `detail` names its status. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed, with the content codes of `createJob`. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listPipelineApplications: {
        parameters: {
            query: {
                stage_id: string;
                /** @description Opaque keyset cursor from the preceding page. */
                cursor?: string;
                limit?: number;
                /**
                 * @description A partial match on the candidate's name or email, case- and accent-insensitive. At least
                 *     three letters or digits after folding (`422 search.too_short`); `422 search.unavailable`
                 *     for a viewer who sees the name or the email masked.
                 */
                q?: string;
                /** @description Time in the current stage: `stage_entered_at` at or after this time. */
                entered_after?: string;
                /** @description Time in the current stage: `stage_entered_at` before this time. */
                entered_before?: string;
                /** @description Scorecard status over the application's counters, every stage included. */
                scorecards?: components["schemas"]["PipelineScorecardFilter"];
            };
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineApplicationPage"];
                };
            };
            /** @description Malformed cursor or query. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid limit or filters, search.too_short, or search.unavailable. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createPipelineApplication: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreatePipelineApplication"];
            };
        };
        responses: {
            /** @description Created. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineApplication"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description application-exists with the existing application_id, job-state-conflict, or pipeline-not-ready. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["PipelineIntakeConflict"];
                };
            };
            /** @description candidate-anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid input. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    movePipelineApplications: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MovePipelineApplications"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BulkStageMove"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description stage-conflict with each stale application_id and current_stage_id, or pipeline-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["BulkPipelineMoveConflict"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid or duplicate items, a target or application from another job, or gate-required: an API key named a rejected or hired stage. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listJobApprovals: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The job's approvals, newest first. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ApprovalList"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.read` in it. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    approveJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ApproveRequest"];
            };
        };
        responses: {
            /** @description The job after the change: `open`. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.approve` in it; or the approver is the user who submitted the job (`self-approval-not-allowed`); or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job Not Ready: the job is incomplete or has a `block` finding. `errors` lists each problem with a `pointer` and a `code` (`job.<what>_required`, `contract_type.not_in_pack`, `requirements.weights_sum`, or `compliance.<rule_id>`); or Validation Failed: `comment` is too long. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    architectJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ArchitectRequest"];
            };
        };
        responses: {
            /** @description The drafted proposal, its guardrail report, and the generation record. Nothing is stored on the job. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ArchitectBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description AI Not Configured: the organization has no usable LLM configuration; or Job State Conflict: the job is not a draft. `detail` names which. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Payload Too Large: the rendered prompt exceeds the configured input limit. */
            413: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Code: `brief.invalid_length`; or the brief is missing, unknown members are present, or a field has the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited or Budget Exhausted: the gateway's rate limit or token budget is reached. `Retry-After` says when to retry. */
            429: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Upstream Failed: the provider failed, or its answer still violated the output schema after the repair attempt. */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: generation accounting could not be confirmed. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    closeJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The job after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getJobIntakeDrops: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobIntakeDrops"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getMatchSettings: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobMatchSettings"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateMatchSettings: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MatchSettingsUpdate"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobMatchSettings"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description `match-settings-changed`. Nothing was stored. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    replaceJobOpenings: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["OpeningRequest"][];
            };
        };
        responses: {
            /** @description The job after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job is not a draft, and `detail` names its status; or an offer, withdrawn or declined ones included, names an opening the body leaves out, which therefore cannot be removed. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `openings.count` (fewer than 1 or more than 100), `openings.filled_removed`, `opening.unknown_id`, `opening.duplicate_id`, `opening.target_start_date_invalid`; or a field is unknown or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    cancelJobOpening: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
                /** @description The opening's ID. */
                opening_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The job after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), no such job in the unit, or no such opening in the job. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    fillJobOpening: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
                /** @description The opening's ID. */
                opening_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The job after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), no such job in the unit, or no such opening in the job. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    reopenJobOpening: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
                /** @description The opening's ID. */
                opening_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The job after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), no such job in the unit, or no such opening in the job. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getPipelineBoard: {
        parameters: {
            query?: {
                limit_per_stage?: number;
                /**
                 * @description A partial match on the candidate's name or email, case- and accent-insensitive. At least
                 *     three letters or digits after folding (`422 search.too_short`); `422 search.unavailable`
                 *     for a viewer who sees the name or the email masked.
                 */
                q?: string;
                /** @description Time in the current stage: `stage_entered_at` at or after this time. */
                entered_after?: string;
                /** @description Time in the current stage: `stage_entered_at` before this time. */
                entered_before?: string;
                /** @description Scorecard status over the application's counters, every stage included. */
                scorecards?: components["schemas"]["PipelineScorecardFilter"];
            };
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineBoard"];
                };
            };
            /** @description Malformed query. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description pipeline-not-ready. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid limit or filters, search.too_short, or search.unavailable. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getPipelineEvents: {
        parameters: {
            query?: {
                /**
                 * @description Opaque cursor from the board read's `events_position` (or a frame's `id`). A
                 *     `Last-Event-ID` header wins over it.
                 */
                after?: string;
            };
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The event stream (text/event-stream). Each frame's id is an opaque cursor; the control events are resync, delayed, live, ended and reconnect. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "text/event-stream": string;
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, or an API key. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description pipeline-not-ready. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description too-many-streams, with Retry-After. */
            429: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getJobRanking: {
        parameters: {
            query?: {
                /** @description Preview weights `overall,recent,seniority`. Stores nothing. */
                weights?: string;
                stage_id?: string;
                cursor?: string;
                not_scored_cursor?: string;
                /** @description 50 when absent. */
                limit?: number;
            };
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobRanking"];
                };
            };
            /** @description Malformed cursor or identifier. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid preview weights or page size. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The ranking could not be read in time; retry. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createReferralLink: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The caller already had a link to the job. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ReferralLink"];
                };
            };
            /** @description Created. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ReferralLink"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job-state-conflict: the job is not open, or its business unit is archived. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    rejectJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RejectRequest"];
            };
        };
        responses: {
            /** @description The job after the change: `draft`. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.approve` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: `comment` is missing (`comment.required`), too long, or holds control characters; or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getScreeningQuestions: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The job's screening questions. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ScreeningQuestionSetBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.read` in it. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), no such job in the unit, or the job has no screening questions. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    putScreeningQuestions: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PutScreeningQuestions"];
            };
        };
        responses: {
            /** @description The stored questions. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ScreeningQuestionSetBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job is `closed` or `filled`. `detail` names its status. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `questions.count`, `question.invalid_length`, `question.duplicate_id`, `criteria.count`, `criterion.invalid_length`, `criterion.duplicate_id`, `follow_up.invalid_length`, `text.control_characters`, and `compliance.<rule_id>` for a text the guardrail blocks; or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A database lock wait timed out. Retry the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listPipelineStages: {
        parameters: {
            query?: {
                include_archived?: boolean;
            };
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The pipeline stages. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineStages"];
                };
            };
            /** @description Malformed query. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The job is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createPipelineStage: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreatePipelineStage"];
            };
        };
        responses: {
            /** @description Replay of a stage creation with the same request key. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineStage"];
                };
            };
            /** @description Created. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineStage"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description pipeline-conflict or job-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid name or placement. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updatePipelineStage: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
                stage_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdatePipelineStage"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineStage"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description pipeline-conflict or job-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid name, placement, or automation. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    archivePipelineStage: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
                stage_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PipelineStage"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description pipeline-conflict or job-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getScorecardTemplate: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
                stage_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The stage's current scorecard template. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["StageScorecardTemplate"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Requires jobs.read. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The job or stage is outside the scope, or has no template. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    putScorecardTemplate: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                job_id: string;
                stage_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["StageTemplateInput"];
            };
        };
        responses: {
            /** @description The saved template. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["StageScorecardTemplate"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Requires jobs.manage. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The job or stage is outside the scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The job is closed or filled. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid attributes. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A required lock was unavailable; retry. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    submitJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The job after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job Not Ready: the job is incomplete or has a `block` finding. `errors` lists each problem with a `pointer` and a `code` (`job.<what>_required`, `contract_type.not_in_pack`, `requirements.weights_sum`, or `compliance.<rule_id>`); or Validation Failed: `comment` is too long. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    unpublishJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The job after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    withdrawJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        /** @description Optional. Omit the body to withdraw the current pending submission. */
        requestBody?: {
            content: {
                "application/json": components["schemas"]["WithdrawRequest"];
            };
        };
        responses: {
            /** @description The job after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Malformed JSON. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job State Conflict: the job is not pending approval, or the supplied approval ID does not match. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Payload Too Large. */
            413: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unsupported Media Type: a nonempty body must be JSON. */
            415: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: a supplied JSON body needs a valid approval ID. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listBusinessUnitMembers: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The unit's members. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MemberList"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller may not read this unit. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listOffers: {
        parameters: {
            query?: {
                status?: components["schemas"]["OfferStatus"];
                job_id?: string;
                cursor?: string;
                limit?: number;
            };
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OfferPage"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["OfferFields"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-state-conflict or job-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid fields. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    approveOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["OfferApprovalRequest"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description not-an-approver or self-approval-not-allowed. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-state-conflict or offer-recipient-changed. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid comment. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    recallOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-state-conflict or job-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-not-ready. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    rejectOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["OfferRejectionRequest"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description not-an-approver. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A comment is required. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    reopenOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-state-conflict or job-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-not-ready. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    resendOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SendOfferRequest"];
            };
        };
        responses: {
            /** @description The offer, in sent_to_candidate. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden or recipient-change-needs-user. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-state-conflict or job-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid fields. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    sendOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SendOfferRequest"];
            };
        };
        responses: {
            /** @description The offer, in sent_to_candidate. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden or recipient-change-needs-user. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-state-conflict or job-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid fields. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    shareOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ShareOfferRequest"];
            };
        };
        responses: {
            /** @description The link, shown once. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SharedOffer"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-state-conflict or offer-contact-unavailable. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid fields. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    submitOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-state-conflict or job-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-not-ready. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    withdrawOffer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                offer_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Offer"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Outside the caller's scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-state-conflict or job-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description offer-not-ready. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listUnitPrivacyRequests: {
        parameters: {
            query?: {
                /** @description Open, scheduled, completed, or rejected. */
                status?: string;
                /** @description Export, erasure, human_review, or dispute. */
                kind?: string;
            };
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The business unit's requests, overdue first. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RequestList"];
                };
            };
            /** @description A filter is invalid. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A staff session is required. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Requires candidates.manage in the unit. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The business unit was not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    recordPrivacyRequestIdentityCheck: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The request ID. */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["IdentityCheck"];
            };
        };
        responses: {
            /** @description The request, now `open`. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RequestEntry"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The caller lacks privacy.manage or failed the origin check. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description No such request in the business unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Phone Changed: `phone_revision` is no longer the candidate's, nothing was recorded; or Conflict: the request is not waiting for an identity check. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate was anonymized. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A statement is missing, or a field is invalid. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    resolvePrivacyRequest: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
                /** @description The request ID. */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ResolveReview"];
            };
        };
        responses: {
            /** @description The completed request. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RequestEntry"];
                };
            };
            /** @description A staff session is required. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Requires candidates.manage in the unit and the public Origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The unit or request was not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The request is not an open review or dispute. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate's personal data has been erased. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The response is invalid. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. For `service-unavailable` nothing was done; retry. For `outcome-unknown` the connection was lost while saving: the request may be resolved. Read it before resolving it again; a stored resolution still sends its email. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listReferralLinks: {
        parameters: {
            query?: {
                /** @description The `next_cursor` of the previous page. */
                cursor?: string;
                /** @description 1 to 100. Default 50. */
                limit?: number;
            };
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ReferralLinkList"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listScorecardRequests: {
        parameters: {
            query?: {
                status?: components["schemas"]["ScorecardStatus"];
                cursor?: string;
                limit?: number;
            };
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The authenticated staff member's own scorecard requests. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ScorecardRequestPage"];
                };
            };
            /** @description Invalid cursor or query. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Requires a staff session with interviews.feedback.write. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The business unit is outside the scope. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Invalid page limit. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getScreeningSession: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                session_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The session. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ScreeningSessionBody"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    cancelScreeningSession: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                session_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The cancelled session. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ScreeningSessionBody"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: the session has already ended. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A database lock wait timed out. Retry the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    confirmScreeningRecipient: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
                session_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConfirmScreeningRecipient"];
            };
        };
        responses: {
            /** @description The session. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ScreeningSessionBody"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The resource is outside the caller's scope or does not exist. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: the session is not marked. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: `confirmation` is not `true`. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A database lock wait timed out. Retry the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    lookupTalentByKey: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TalentKeyLookup"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TalentKeyLookupResult"];
                };
            };
            /** @description Malformed Request: the body is not JSON. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: an API key, or no `candidates.pii.read` in the unit. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    searchTalentPoolInPlainWords: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["NaturalSearchRequest"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["NaturalSearchResult"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: an API key, or no `candidates.pii.read` in the unit. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Ai-not-configured. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Payload too large. */
            413: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal error. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The AI provider failed. */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    searchTalentPool: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TalentSearchRequest"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TalentSearchResult"];
                };
            };
            /** @description Malformed Request: the body is not JSON, or the cursor does not open. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: an API key, or no `candidates.pii.read` in the unit. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    unarchiveBusinessUnit: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The business unit's ID. */
                business_unit_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The active business unit. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BusinessUnitBody"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `business_units.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such unit in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: another active business unit has its name. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createComplianceExport: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ComplianceExportBody"];
            };
        };
        responses: {
            /** @description The pack as a JSON document. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ComplianceExportDocument"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `privacy.read` (`dpo`) or `privacy.manage` (`eu_ai_act`, every API key); Enterprise Feature: this is the Community build; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: `business_unit_id` is not a unit of the organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: an unknown `pack` (`fcra` too), or a `from` and `to` that are not a valid RFC 3339 period. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited: an `eu_ai_act` pack verifies the chain, and the organization ran 5 verifications this hour. */
            429: {
                headers: {
                    /** @description Seconds until the limit resets. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable, in one of two cases that `detail` tells apart. Export storage is not configured on this server: only an operator can fix it. Or export admission or spool storage is unavailable: retry later or request a smaller export. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listCountries: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Every assigned country, in alphabetical order of code. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CountryList"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getCountryJobProfile: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description An officially assigned ISO 3166-1 alpha-2 code, uppercase, such as `BR`. */
                country_code: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The country's job profile. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CountryJobProfile"];
                };
            };
            /** @description Not Found: not an assigned ISO 3166-1 alpha-2 code in uppercase. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getCountryPrivacyProfile: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description An officially assigned ISO 3166-1 alpha-2 code, uppercase, such as `DE`. */
                country_code: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The country's privacy profile. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CountryPrivacyProfile"];
                };
            };
            /** @description Not Found: not an assigned ISO 3166-1 alpha-2 code in uppercase. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getEdition: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The effective edition of the install. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["EditionInfo"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    downloadFile: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The download token of a signed URL. */
                token: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The file, as an attachment with the canonical media type of its kind. */
            200: {
                headers: {
                    /** @description Always `attachment`. */
                    "Content-Disposition"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/pdf": components["schemas"]["FileContent"];
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document": components["schemas"]["FileContent"];
                    "audio/ogg": components["schemas"]["FileContent"];
                    "image/jpeg": components["schemas"]["FileContent"];
                    "image/png": components["schemas"]["FileContent"];
                };
            };
            /** @description Not Found: the token is malformed, tampered with, expired, or unknown, or the file was erased. These cases are indistinguishable. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: object storage is not configured. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listInvitations: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The pending invitations. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InvitationList"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `users.manage`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createInvitation: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateInvitation"];
            };
        };
        responses: {
            /** @description The invitation; its email was sent. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InvitationBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `users.manage`, or `owners.manage` to invite an owner or to replace an owner's pending invitation; an API key invites a `member` only and never replaces a pending `owner` or `admin` invitation; Enterprise Feature: `client_reviewer` in the Community Edition; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: a business unit of a membership is not in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: a user of this organization already has this email address, or an overlapping request for the same address committed first. Repeat the operation. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `email.invalid`, `memberships.too_many`, `memberships.not_member`, `memberships.duplicate_unit`, `memberships.archived_unit`, `memberships.client_reviewer_not_external`; or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Upstream Failed: the email service failed. Nothing was stored. */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: email sending is not configured, or a lock wait timed out (`Retry-After` says when to retry). Nothing was stored. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    acceptInvitation: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AcceptInvitation"];
            };
        };
        responses: {
            /** @description The new account, signed in. The session cookie is set. */
            200: {
                headers: {
                    /** @description The `__Host-talvoro_session` cookie. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Me"];
                };
            };
            /** @description Invalid Token: the link is unknown, expired, accepted, revoked, or replaced by a newer one. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: the request carries an `Authorization` header, so it signs nothing in. Nothing changes and the invitation still works. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The invitation requires an Enterprise feature, or `Origin` is missing or not the public origin. Nothing changes and the invitation still works. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: a user of this organization has had this email address since the invitation was sent. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `display_name.invalid_length`, `display_name.control_characters`, `password.too_short`, `password.too_long`, `password.equals_email`, `memberships.archived_unit` (no grant remains for a reviewer); or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed and the invitation still works. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    lookUpInvitation: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InvitationLookup"];
            };
        };
        responses: {
            /** @description The organization and the invited address. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InvitationPreviewBody"];
                };
            };
            /** @description Invalid Token: the link is unknown, expired, accepted, revoked, or replaced by a newer one. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    revokeInvitation: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The invitation's ID. */
                invitation_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Revoked. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner invitation; an API key on a pending `owner` or `admin` invitation; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no pending invitation with this ID in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    resendInvitation: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The invitation's ID. */
                invitation_id: string;
            };
            cookie?: never;
        };
        /** @description Optional. Omit the body to send the email in `en-US`. */
        requestBody?: {
            content: {
                "application/json": components["schemas"]["ResendInvitation"];
            };
        };
        responses: {
            /** @description The invitation with its new expiry; the email was sent. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InvitationBody"];
                };
            };
            /** @description Malformed Request: the body is not valid JSON. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner invitation; an API key on a pending `owner` or `admin` invitation; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no pending invitation with this ID in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: an overlapping request for the same invitation committed first, or a revocation committed during the send. Nothing changed. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Payload Too Large. */
            413: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unsupported Media Type: a nonempty body must be JSON. */
            415: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: the body has an unknown field, or `locale` is not `en-US` or `pt-BR`. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Upstream Failed: the email service failed. The previous link still works. */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: email sending is not configured, or a lock wait timed out (`Retry-After` says when to retry). The previous link still works. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getLicense: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The license status. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["LicenseStatus"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired, ended, or was revoked. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `license.read`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getLlmCredentials: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The configuration, without the key. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["LlmCredentials"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `llm_credentials.manage`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: the organization has no LLM configuration. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    putLlmCredentials: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PutLlmCredentials"];
            };
        };
        responses: {
            /** @description The configuration after the change, without the key. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["LlmCredentials"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `llm_credentials.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description LLM Credentials Changed: the stored configuration is not the `expected_version`. Nothing was stored. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `expected_version.invalid`, `base_url.invalid`, `model.invalid_length`, `api_key.invalid_length`, `api_key.required` (the provider needs a key and none is submitted, and none is stored for the same `provider` and `base_url`); or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Encryption Not Configured: a key was submitted and the server has no `SECRETS_ENCRYPTION_KEYS`. Nothing was stored. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    deleteLlmCredentials: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description No configuration is stored any more. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `llm_credentials.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listMcpKeys: {
        parameters: {
            query?: {
                /** @description The `next_cursor` of the previous page. */
                cursor?: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A page of keys. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OrganizationMcpKeyList"];
                };
            };
            /** @description Malformed Request: `cursor` is not one this API returned. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no live user session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `api_keys.manage`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    revokeMcpKey: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The key's ID. */
                mcp_key_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Revoked, now or before. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated: no live user session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `api_keys.manage`; or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no MCP key with this ID in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A database lock wait timed out. Retry the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getMe: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The signed-in user, or the API key. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Me"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired, ended, or was revoked. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listMyGateProposals: {
        parameters: {
            query?: {
                /** @description `pending` (default), `confirmed`, `superseded`, `expired`, or `cancelled`. */
                status?: string;
                /** @description The `next_cursor` of the previous page. */
                cursor?: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A page of your proposals. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["GateProposalList"];
                };
            };
            /** @description Malformed request: unknown status or cursor. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: an API key. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    cancelGateProposal: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The proposal's ID. */
                proposal_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The proposal is not pending. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: an API key; or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: you have no such proposal. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    confirmGateProposal: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The proposal's ID. */
                proposal_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The job after the decision, as the approve or reject route answers. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobBody"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: an API key, or you lack `jobs.approve` in the unit; or `self-approval-not-allowed`; or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: you have no such proposal. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict with `code` `proposal-stale`, `proposal-expired`, or `proposal-used`. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Job Not Ready, or Validation Failed, as the approve and reject routes answer. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listMyMcpKeys: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Your keys. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["McpKeyList"];
                };
            };
            /** @description Unauthenticated: no live user session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `mcp_keys.manage_own` or is an API key. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createMcpKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateMcpKey"];
            };
        };
        responses: {
            /** @description Created. The only response that carries the full key. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CreatedMcpKey"];
                };
            };
            /** @description Unauthenticated: no live user session; or Invalid Credentials: the current password is wrong. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `mcp_keys.manage_own`, is an API key, or has no password (`code` `password-required`); or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: 5 live keys already (`code` `mcp_keys.limit`). */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `name.invalid_length`, `name.control_characters`, `expires_at.invalid`, `expires_at.in_past`, `expires_at.too_far`; or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited: too many failed password attempts. The password was not checked. */
            429: {
                headers: {
                    /** @description Seconds until the limit resets. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A database lock wait timed out. Retry the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    revokeMyMcpKey: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The key's ID. */
                mcp_key_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Revoked, now or before. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated: no live user session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `mcp_keys.manage_own` or is an API key; or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: you have no MCP key with this ID. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A database lock wait timed out. Retry the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listMyOfferApprovals: {
        parameters: {
            query?: {
                cursor?: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OfferPage"];
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    changePassword: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PasswordChange"];
            };
        };
        responses: {
            /** @description The password is changed; every other session of the user has ended. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated: no session, or it expired or ended; or Invalid Credentials: the current password is wrong. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the request is authenticated by an API key, which never changes its creator's password; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `new_password.too_short`, `new_password.too_long`, `new_password.equals_email`; or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited: too many failed attempts for this account or from this address. The password was not checked. */
            429: {
                headers: {
                    /** @description Seconds until the limit resets. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock the change needs was not granted within the lock timeout. Nothing was written and the failed attempt stays counted; repeat the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before repeating the request. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listMessagingAccounts: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The organization's accounts. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MessagingAccountList"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `messaging.manage`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createMessagingAccount: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateMessagingAccount"];
            };
        };
        responses: {
            /** @description The account, and for WhatsApp its verify token. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CreatedMessagingAccount"];
                };
            };
            /** @description Unauthenticated: no live user session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `messaging.manage` (an API key never holds it); or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: the organization already has an active account of this kind. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `display_name.invalid_length`, `display_name.control_characters`, `sender_id.invalid`, `provider_account_id.invalid`, `provider_account_id.unavailable`, `access_secret.invalid`, `webhook_secret.required`, `webhook_secret.invalid`, `webhook_secret.not_allowed`, `webhook_secret.unavailable`, `templates.not_allowed`, `templates.name_invalid`, `templates.language_invalid`, `kind.unsupported`; or a field is missing, unknown, or of the wrong type. The provider's own check may add more. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Encryption Not Configured: the server has no `SECRETS_ENCRYPTION_KEYS`. Service Unavailable: the screening hash key is unavailable, or a database lock wait timed out (retry). Nothing was stored. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateMessagingAccount: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The account's ID. */
                account_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateMessagingAccount"];
            };
        };
        responses: {
            /** @description The account after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MessagingAccount"];
                };
            };
            /** @description Unauthenticated: no live user session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `messaging.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such account in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: the account changed while the request ran, or it is disabled. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. The codes of `createMessagingAccount`; `session_open` when `sender_id` or `provider_account_id` changes while a screening session is open on the account; or a field is unknown or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Encryption Not Configured: a secret was submitted and the server has no `SECRETS_ENCRYPTION_KEYS`. Service Unavailable: a secret was submitted and the screening hash key is unavailable, or a database lock wait timed out (retry). */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    disableMessagingAccount: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The account's ID. */
                account_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The account, disabled. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MessagingAccount"];
                };
            };
            /** @description Unauthenticated: no live user session. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the caller lacks `messaging.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such account in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A database lock wait timed out. Retry the request. */
            503: {
                headers: {
                    /** @description Seconds to wait before retrying. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getCurrentOffer: {
        parameters: {
            query?: never;
            header: {
                /** @description `Offer <token>`, from the link. */
                Authorization: string;
                /** @description The proof grant of a phone-bound offer. */
                "Offer-Proof"?: string | null;
            };
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The offer, or its expired state. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CurrentOffer"];
                };
            };
            /** @description Invalid-token: one body for every refusal. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    acceptCurrentOffer: {
        parameters: {
            query?: never;
            header: {
                /** @description `Offer <token>`, from the link. */
                Authorization: string;
                /** @description The proof grant of a phone-bound offer. */
                "Offer-Proof"?: string | null;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AcceptOfferRequest"];
            };
        };
        responses: {
            /** @description Accepted. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OfferState"];
                };
            };
            /** @description Invalid-token. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Csrf-rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Offer-expired or offer-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A digest or version that is not current, no agreement, or the name's length. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    declineCurrentOffer: {
        parameters: {
            query?: never;
            header: {
                /** @description `Offer <token>`, from the link. */
                Authorization: string;
                /** @description The proof grant of a phone-bound offer. */
                "Offer-Proof"?: string | null;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["DeclineOfferRequest"];
            };
        };
        responses: {
            /** @description Declined. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OfferState"];
                };
            };
            /** @description Invalid-token. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Csrf-rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Offer-expired or offer-state-conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getOfferProofPrompt: {
        parameters: {
            query?: never;
            header: {
                /** @description `Offer <token>`, the entry credential. */
                Authorization: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Show the code prompt. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OfferProofPrompt"];
                };
            };
            /** @description Invalid-token: one body for every refusal. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    requestOfferProof: {
        parameters: {
            query?: never;
            header: {
                /** @description `Offer <token>`, the entry credential. */
                Authorization: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Acknowledged. */
            202: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OfferProofRequested"];
                };
            };
            /** @description Invalid-token. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Csrf-rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    verifyOfferProof: {
        parameters: {
            query?: never;
            header: {
                /** @description `Offer <token>`, the entry credential. */
                Authorization: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["VerifyOfferProof"];
            };
        };
        responses: {
            /** @description The proof grant. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OfferProofGrant"];
                };
            };
            /** @description Invalid-token: one body for every refusal. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Csrf-rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getOrganization: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The caller's organization. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Organization"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `organization.read`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateOrganization: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateOrganization"];
            };
        };
        responses: {
            /** @description The organization after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Organization"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `organization.manage`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: `name` is not 1 to 120 characters (`name.invalid_length`), or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listPortalAiEvaluations: {
        parameters: {
            query?: {
                /** @description `next_cursor` of the page before, or `ai_evaluations_next_cursor` of the overview. */
                cursor?: string;
                /** @description 1 to 100; 50 without it. */
                limit?: number;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description One page of the candidate's AI evaluations. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalAiEvaluationList"];
                };
            };
            /** @description Malformed Request: the cursor or the limit is not valid. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A valid portal session is required. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Identity Check Required: the session was opened by a phone code. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    redeemApplicationConfirmation: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ApplicationConfirmationToken"];
            };
        };
        responses: {
            /** @description The confirmation session is open. Nothing is confirmed. */
            200: {
                headers: {
                    /** @description The `__Host-talvoro_confirmation` session cookie. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Invalid Token: the link is unknown, expired, or used. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: the request carries an `Authorization` header. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. The link still works. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listApplicationSubmissions: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The unconfirmed submissions, newest first. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["UnconfirmedSubmissions"];
                };
            };
            /** @description Unauthenticated: no such session, or it ended, or its candidate no longer holds the proven email. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    confirmApplicationSubmission: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                submission_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Confirmed. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ApplicationConfirmation"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unknown, older than 48 hours, or made under another email or unit. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description submission-cap or job-state-conflict. The submission is deleted. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. Nothing was done; retry. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listPortalApplications: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The candidate's applications. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalApplicationList"];
                };
            };
            /** @description Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getPortalCapabilities: {
        parameters: {
            query: {
                organization_slug: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The flags. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalCapabilities"];
                };
            };
            /** @description Validation Failed: `organization_slug` is missing. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    requestPortalCode: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PortalCodeRequest"];
            };
        };
        responses: {
            /** @description Accepted. The same shape whether or not a candidate holds the number. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalCodeAccepted"];
                };
            };
            /** @description Unauthenticated: the request carries an `Authorization` header, which no portal request may. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `phone.invalid_format`, `phone.country_required`, `locale.invalid`. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: too many portal requests are in progress. Nothing was done; retry later. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    recoverPortalCode: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PortalCodeRecoverRequest"];
            };
        };
        responses: {
            /** @description Signed in to the candidate's record, with the cookie. */
            200: {
                headers: {
                    /** @description The `__Host-talvoro_portal` session cookie. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalMe"];
                };
            };
            /** @description Unauthenticated: the request carries an `Authorization` header, which no portal request may. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Code: `code.invalid`, for every pair that does not open a session. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. No cookie is set; ask for a new code. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    selectPortalCodeUnit: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PortalCodeSelectRequest"];
            };
        };
        responses: {
            /** @description Signed in to that unit's record. */
            200: {
                headers: {
                    /** @description The `__Host-talvoro_portal` session cookie. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalMe"];
                };
            };
            /** @description Invalid Token: the token is unknown, expired or used, or its candidate no longer holds the number. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: the request carries an `Authorization` header, which no portal request may. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. No cookie is set; request a new code. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    verifyPortalCode: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PortalCodeVerifyRequest"];
            };
        };
        responses: {
            /** @description Signed in (the overview, with the cookie), the units to choose from, or the confirmation of an application (no cookie). */
            200: {
                headers: {
                    /** @description The `__Host-talvoro_portal` session cookie, when signed in. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalCodeVerified"];
                };
            };
            /** @description Unauthenticated: the request carries an `Authorization` header, which no portal request may. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description submission-cap or job-state-conflict, for the code of an application. The submission is deleted. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Code: `code.invalid`, for every code that does not open a session. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. No cookie is set; request a new code. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getPortalConsentReceipt: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The ledger row's ID. */
                consent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The receipt. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConsentReceipt"];
                };
            };
            /** @description Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such ledger row of the signed-in candidate. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    putPortalConsent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The consent purpose. */
                purpose: components["schemas"]["PurposeBody"];
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConsentDecision"];
            };
        };
        responses: {
            /** @description The purpose's state and the receipt of its latest ledger row. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConsentDecisionResult"];
                };
            };
            /** @description Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. `consent.phone_not_enrolled`: a grant on the proof of a phone that is not enrolled for grants, has lapsed, or whose code was requested before the enrollment. `consent.phone_shared_number`: a grant on a number that another record of the organization holds. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such purpose. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Portal Session Changed: the reference belongs to a different session. Notice Changed: the grant names a notice version or hash that is not the current one. Erasure Scheduled: a grant while the candidate's erasure is scheduled behind a legal hold. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate Anonymized: the candidate's personal data was erased. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. For `service-unavailable` the candidate's record stayed locked by another change, or too many portal requests are in progress: nothing was done; retry the request. For `outcome-unknown` the connection was lost while saving: the decision may be saved. Do not repeat the request blindly; read the current consent state (`GET /v1/portal/me`) and decide again. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    erasePortalCandidate: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PortalErasureRequest"];
            };
        };
        responses: {
            /** @description The erasure receipt. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErasureBody"];
                };
            };
            /** @description Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Identity Check Required: the session was opened by a phone code, which never erases directly. Recent Sign-In Required: the portal session was opened more than 15 minutes ago; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Portal Session Changed: the reference belongs to a different session. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: `session_reference` is missing or empty, `confirm` is missing or not `true` (`confirm.required`), or a field is unknown. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. For `service-unavailable` the candidate's record stayed locked by another change, or too many portal requests are in progress: nothing was done; retry the request. For `outcome-unknown` the connection was lost while saving: the erasure may have been recorded. Do not resubmit blindly: retry once; `401` then means the erasure was recorded (the candidate is anonymized and the session ended) or the session expired, and a repeated request never records a second erasure or audit entry. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    downloadPortalExport: {
        parameters: {
            query?: never;
            header: {
                /** @description Reference from the displayed portal overview. */
                "Talvoro-Portal-Session-Reference": string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The JSON candidate export. */
            200: {
                headers: {
                    /** @description private, no-store */
                    "Cache-Control"?: string;
                    /** @description An attachment. */
                    "Content-Disposition"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CandidateExport"];
                };
            };
            /** @description A valid portal session is required. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The request comes from another site (`Sec-Fetch-Site` or `Origin`); or Identity Check Required: the session was opened by a phone code, which never exports directly. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Portal Session Changed: the reference belongs to a different session. */
            409: {
                headers: {
                    /** @description private, no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: the session reference header is missing or empty. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. For `service-unavailable` the candidate's record stayed locked by another change, or too many portal requests are in progress: nothing was done; retry the request. For `outcome-unknown` the connection was lost while saving: the export may be recorded. Do not repeat the request blindly; read the requests (`GET /v1/portal/me`) first. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    requestPortalLink: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PortalLinkRequest"];
            };
        };
        responses: {
            /** @description Accepted. The same empty response whether or not a candidate exists. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated: the request carries an `Authorization` header, which no portal request may. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Code: `email.invalid`; or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited: too many link requests from this address (20 per hour). */
            429: {
                headers: {
                    /** @description Seconds until the limit resets. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: too many portal requests are in progress. Nothing was done; retry the request later. The answer does not depend on the account. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getPortalMe: {
        parameters: {
            query?: {
                /**
                 * @description `en-US` or `pt-BR`. Only a phone session uses it: it renders the notices in that locale
                 *     (`en-US` when absent). A link session ignores it. Any other value is `422`.
                 */
                locale?: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The signed-in candidate's overview. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalMe"];
                };
            };
            /** @description Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: `locale` is not `en-US` or `pt-BR`. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createPortalPrivacyRequest: {
        parameters: {
            query?: never;
            header?: {
                /** @description A UUID that is new for each submission and reused on every retry of it. The request is stored once per key; a replay answers `200` with it. */
                "Idempotency-Key"?: string | null;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateReviewRequest"];
            };
        };
        responses: {
            /** @description A replay: a request with this `Idempotency-Key` already exists for the candidate, and this is it. Nothing new was stored and no audit entry was written. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RequestEntry"];
                };
            };
            /** @description The new request and its deadline. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RequestEntry"];
                };
            };
            /** @description A valid portal session is required. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The request must carry the public Origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The evaluation does not belong to this candidate, or the request a replay names was filed under an email or phone the candidate no longer holds. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Portal Session Changed: the reference belongs to a different session. Conflict: the `Idempotency-Key` was already used for a different request. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The request is invalid, or the `Idempotency-Key` header is not a UUID. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. For `service-unavailable` the candidate's record stayed locked by another change, or too many portal requests are in progress: nothing was done; retry the request with the same `Idempotency-Key`. For `outcome-unknown` the connection was lost while saving: the request may exist. Retry with the same `Idempotency-Key`; it stores the request once and answers `200` with it when the first attempt had committed. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getPortalPrivacyRequest: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The request ID. */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The request, with the answer when resolved. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalRequestDetail"];
                };
            };
            /** @description A valid portal session is required. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate has no such request. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    confirmPortalPrivacyRequest: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The request ID. */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConfirmRequest"];
            };
        };
        responses: {
            /** @description An export: the candidate export JSON as an attachment; an erasure: the receipt (`ErasureBody`). */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalConfirmation"];
                };
            };
            /** @description A valid portal session is required. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Identity Check Required: the session was opened by a phone code. Recent Sign-In Required (erasure). CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The candidate has no such request. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Portal Session Changed; or Conflict: the request is not waiting for an identity check, or its export is no longer open to this session. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description `confirm` is not `true`, or `session_reference` is missing. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createPortalSession: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PortalSessionRequest"];
            };
        };
        responses: {
            /** @description Signed in to the portal. */
            200: {
                headers: {
                    /** @description The `__Host-talvoro_portal` session cookie. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PortalMe"];
                };
            };
            /** @description Invalid Token: the link is unknown, expired, or used. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: the request carries an `Authorization` header, which no portal request may. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. The link still works. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Candidate Anonymized: the candidate's personal data was erased. */
            410: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description No cookie is set. For urn:talvoro:problem:service-unavailable, the database confirmed a rollback: retry with the same link. For urn:talvoro:problem:portal-link-consumed, the link is spent or may be (the commit outcome is unknown, or sign-in could not finish after it): request a new link. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    deleteCurrentPortalSession: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Signed out, or there was no applicant session. Both cookies are cleared. */
            204: {
                headers: {
                    /** @description Clears the `__Host-talvoro_portal` and `__Host-talvoro_confirmation` cookies. */
                    "Set-Cookie"?: string;
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description CSRF Rejected: `Origin` is missing or not the public origin. The sessions are kept. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: too many portal requests are in progress. The sessions and cookies are kept; retry the request. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listPrivacyRequests: {
        parameters: {
            query?: {
                /** @description Filter by business unit. */
                business_unit_id?: string;
                /** @description Open, scheduled, completed, or rejected. */
                status?: string;
                /** @description Export, erasure, human_review, or dispute. */
                kind?: string;
                /** @description Filter by whether the request is overdue. */
                overdue?: boolean;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The filtered register, overdue first. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RequestList"];
                };
            };
            /** @description A filter is invalid. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description A staff session is required. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Requires privacy.read. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    eraseApplicationSubmissions: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SubmissionErasureRequest"];
            };
        };
        responses: {
            /** @description How many submissions were deleted. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SubmissionErasureResult"];
                };
            };
            /** @description A staff session is required. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Requires a user with organization-wide privacy.manage. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: too many erasures are in progress. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getCodeChannel: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The channel, the day, and the four lanes. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CodeChannelStatus"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The caller lacks privacy.read. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: too many requests are in progress. Nothing was done; retry the request. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    putCodeChannelCeiling: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SetDailyCeiling"];
            };
        };
        responses: {
            /** @description The status after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CodeChannelStatus"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The caller lacks privacy.manage, or failed the origin check. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: `daily_ceiling` is outside 40 to 10,000 (`daily_ceiling.out_of_range`), or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    raiseCodeChannelToday: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RaiseToday"];
            };
        };
        responses: {
            /** @description The status after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CodeChannelStatus"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The caller lacks privacy.manage, or failed the origin check. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed: `today_ceiling` is not above today's ceiling or above 10,000 (`today_ceiling.out_of_range`), or a field is missing, unknown, or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getConfirmationEmails: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConfirmationEmailUsage"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateConfirmationEmails: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateConfirmationEmails"];
            };
        };
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConfirmationEmailUsage"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    requestApplicationCode: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The organization's slug. */
                organization_slug: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ApplicationCodeRequest"];
            };
        };
        responses: {
            /** @description Accepted. The same shape in every case. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ApplicationCodeChallenge"];
                };
            };
            /** @description Unauthenticated: the request carries an `Authorization` header. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited. */
            429: {
                headers: {
                    /** @description Seconds until the limit resets. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listPublicCareerSites: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                organization_slug: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PublicCareerSites"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getPublicCareerSite: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                organization_slug: string;
                career_site_slug: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Success. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PublicCareerSite"];
                };
            };
            /** @description Not found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getJobFeed: {
        parameters: {
            query?: {
                /** @description Limit the feed to the unit with this published career site. */
                career_site?: string;
            };
            header?: never;
            path: {
                /** @description The organization's slug. */
                organization_slug: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The feed. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/xml": string;
                };
            };
            /** @description Malformed request. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: the same answer whatever the cause. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listPublicJobs: {
        parameters: {
            query?: {
                /** @description The `next_cursor` of the previous page. */
                cursor?: string;
                /** @description 1 to 100. Default 50. */
                limit?: number;
                /** @description Published career site slug. When given, the response includes the site's facets. */
                career_site?: string;
                /** @description ISO 3166-1 alpha-2, uppercase. */
                country_code?: string;
                department?: string;
            };
            header?: never;
            path: {
                /** @description The organization's slug. */
                organization_slug: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A page of the organization's open jobs. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PublicJobListBody"];
                };
            };
            /** @description Malformed Request: `limit` is outside 1 to 100, `cursor` is not one this API returned, or a filter holds a control character. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: the same answer for an unknown organization and for an organization without an open job. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getPublicJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The organization's slug. */
                organization_slug: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The open job. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PublicJobBody"];
                };
            };
            /** @description Not Found: the same answer whatever the cause. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getApplicationForm: {
        parameters: {
            query?: {
                /** @description The notices' language. en-US when absent. */
                locale?: components["schemas"]["JobLanguageName"];
            };
            header?: never;
            path: {
                /** @description The organization's slug. */
                organization_slug: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The form. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ApplicationForm"];
                };
            };
            /** @description Not Found: the same answer whatever the cause. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    submitApplication: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The organization's slug. */
                organization_slug: string;
                /** @description The job's ID. */
                job_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "multipart/form-data": components["schemas"]["ApplicationUpload"];
            };
        };
        responses: {
            /** @description Accepted. The same shape in every case. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ApplicationReceipt"];
                };
            };
            /** @description Unauthenticated: the request carries an `Authorization` header. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description `notice-changed` or `form-changed`. Nothing was stored. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Payload Too Large. */
            413: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description `validation-failed` or `unsupported-file`. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate Limited: 10 applications per address per hour. */
            429: {
                headers: {
                    /** @description Seconds until the limit resets. */
                    "Retry-After"?: number;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. Nothing was stored; retry later. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getRoleMatrix: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The role matrix. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RoleMatrix"];
                };
            };
            /** @description Unauthenticated: no session, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `roles.read` (a member whose memberships are all `client_reviewer`). */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getSchedulingState: {
        parameters: {
            query?: never;
            header: {
                /** @description `Scheduling <token>`, the link token. */
                Authorization: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The link's state. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SchedulingState"];
                };
            };
            /** @description Invalid-token: one body for every refused link. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    bookSchedulingSlot: {
        parameters: {
            query?: never;
            header: {
                /** @description `Scheduling <token>`, the link token. */
                Authorization: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["BookSchedulingSlot"];
            };
        };
        responses: {
            /** @description The state with the booking. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SchedulingState"];
                };
            };
            /** @description Invalid-token: one body for every refused link. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Csrf-rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Slot-unavailable, link-already-booked, or reminder-destination-changed (with the current state in `scheduling`). After link-already-booked, read the state. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["SchedulingConflict"];
                };
            };
            /** @description Validation-failed. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Calendar-unavailable: retryable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getSchedulingCalendarFile: {
        parameters: {
            query?: never;
            header: {
                /** @description `Scheduling <token>`, the link token. */
                Authorization: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The calendar file. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    /** @description attachment */
                    "Content-Disposition"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "text/calendar": string;
                };
            };
            /** @description Invalid-token: one body for every refused link. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not-found: no confirmed booking. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    cancelSchedulingBooking: {
        parameters: {
            query?: never;
            header: {
                /** @description `Scheduling <token>`, the link token. */
                Authorization: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ChangeSchedulingBooking"];
            };
        };
        responses: {
            /** @description The cancelled state. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SchedulingState"];
                };
            };
            /** @description Invalid-token: one body for every refused link. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Csrf-rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Booking-changed (with the current state in `scheduling`) or scheduling-change-closed. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["SchedulingConflict"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    rescheduleSchedulingBooking: {
        parameters: {
            query?: never;
            header: {
                /** @description `Scheduling <token>`, the link token. */
                Authorization: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ChangeSchedulingBooking"];
            };
        };
        responses: {
            /** @description The state, open again. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SchedulingState"];
                };
            };
            /** @description Invalid-token: one body for every refused link. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Csrf-rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Booking-changed (with the current state in `scheduling`) or scheduling-change-closed. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["SchedulingConflict"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listSchedulingSlots: {
        parameters: {
            query: {
                /** @description The first instant of the range. */
                from: string;
                /** @description The end of the range, not included. */
                to: string;
            };
            header: {
                /** @description `Scheduling <token>`, the link token. */
                Authorization: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The free slots. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SchedulingSlots"];
                };
            };
            /** @description Invalid-token: one body for every refused link. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Link-already-booked. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation-failed: a missing or malformed from or to, to <= from, or more than 336 hours. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Calendar-unavailable: retryable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getCurrentScreening: {
        parameters: {
            query?: never;
            header: {
                /** @description `Screening <token>`, from the link. */
                Authorization: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The page of the link's screening. */
            200: {
                headers: {
                    /** @description no-store */
                    "Cache-Control"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CurrentScreening"];
                };
            };
            /** @description Invalid-token: one body for every refusal. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Rate limited. */
            429: {
                headers: {
                    /** @description When the client may retry. */
                    "Retry-After"?: string;
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable: service unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getSsoConfiguration: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The OIDC configuration without the client secret. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SsoConfiguration"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden or Enterprise Feature. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description No configuration exists for this organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    putSsoConfiguration: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PutSsoConfiguration"];
            };
        };
        responses: {
            /** @description The saved configuration without the client secret. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SsoConfiguration"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, CSRF Rejected, or Enterprise Feature. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description SSO Configuration Changed: the stored configuration is not the `expected_version`. Nothing was stored. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description The configuration or the issuer's discovery document is invalid. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Encryption Not Configured. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    deleteSsoConfiguration: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The organization has no OIDC configuration. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, CSRF Rejected, or Enterprise Feature. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listUsers: {
        parameters: {
            query?: {
                /** @description Only users with this status. Default: every user. */
                status?: components["schemas"]["UserStatusName"];
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The users. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["UserList"];
                };
            };
            /** @description Malformed Request: a query parameter has the wrong value. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `users.read`. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateUser: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The user's ID. */
                user_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateUser"];
            };
        };
        responses: {
            /** @description The user after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["UserBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner; an API key on an owner or an admin, or promoting anyone to `admin` or `owner`; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such user in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: the change would leave the organization without an active owner; or User Access Changed: `expected_access_version` is out of date. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `display_name.invalid_length`, `display_name.control_characters`, `expected_access_version.invalid_format`; or a field is unknown or of the wrong type. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    deactivateUser: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The user's ID. */
                user_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The deactivated user; their sessions have ended. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["UserBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner; an API key on an owner or an admin; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such user in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: the caller's own account, or the organization's last active owner. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    replaceUserMemberships: {
        parameters: {
            query?: {
                /**
                 * @description The `access_version` the caller saw. When the user's stored access has another version,
                 *     the answer is `409 user-access-changed` and nothing is written, unless the requested set
                 *     is already the stored one of a `member`.
                 */
                expected_access_version?: string;
            };
            header?: never;
            path: {
                /** @description The user's ID. */
                user_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MembershipBody"][];
            };
        };
        responses: {
            /** @description The user with the new memberships. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["UserBody"];
                };
            };
            /** @description Malformed Request: a query parameter has the wrong value. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner; an API key on an owner or an admin (checked before the `422`); Enterprise Feature: `client_reviewer` in the Community Edition; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: the user or a business unit is not in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description User Access Changed: `expected_access_version` is out of date. Nothing changed. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed. Codes: `expected_access_version.invalid_format`, `memberships.not_member` (an owner or admin), `memberships.duplicate_unit`, `memberships.archived_unit`, `memberships.client_reviewer_not_external`; a list above 100 entries is `memberships.too_many`; or the body is not an array of memberships. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    reactivateUser: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description The user's ID. */
                user_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The active user. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["UserBody"];
                };
            };
            /** @description Unauthenticated: no session or API key, or it expired or ended. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner; an API key on an owner or an admin; or CSRF Rejected: `Origin` is missing or not the public origin. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found: no such user in the caller's organization. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listWebhookEndpoints: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Every endpoint of the organization, oldest first. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WebhookEndpointList"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    createWebhookEndpoint: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateWebhookEndpoint"];
            };
        };
        responses: {
            /** @description The endpoint and its signing secret, shown only here. */
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WebhookEndpointWithSecret"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden: the principal lacks `webhooks.manage`; or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: 10 endpoints exist (`code` `webhooks.limit`). */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed, or Webhook URL Rejected with the rule in `code`. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Encryption Not Configured (nothing was stored), or a lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    getWebhookEndpoint: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                endpoint_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The endpoint. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WebhookEndpoint"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    deleteWebhookEndpoint: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                endpoint_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Deleted with its deliveries; none is attempted again. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    updateWebhookEndpoint: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                endpoint_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateWebhookEndpoint"];
            };
        };
        responses: {
            /** @description The endpoint after the change. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WebhookEndpoint"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Validation Failed, or Webhook URL Rejected. */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    listWebhookDeliveries: {
        parameters: {
            query?: {
                /** @description Only deliveries of this status. */
                status?: string;
                /** @description The `next_cursor` of the previous page. */
                cursor?: string;
            };
            header?: never;
            path: {
                endpoint_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A page, newest first. Deliveries are kept 30 days. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WebhookDeliveryList"];
                };
            };
            /** @description Malformed Request: an unknown `status` or `cursor`. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    redeliverWebhook: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                endpoint_id: string;
                delivery_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A new delivery of the same event is queued. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WebhookDeliveryAccepted"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Conflict: the original is still pending, or the endpoint is disabled and the delivery is not a test (`code` `webhooks.endpoint_disabled`). */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    rotateWebhookSecret: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                endpoint_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The endpoint and its new secret, shown only here. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WebhookEndpointWithSecret"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Encryption Not Configured, or a lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    testWebhookEndpoint: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                endpoint_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description A `webhook.test` delivery is queued, also for a disabled endpoint. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WebhookDeliveryAccepted"];
                };
            };
            /** @description Unauthenticated. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Forbidden, or CSRF Rejected. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Not Found. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Retryable lock timeout. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    verifyWhatsappWebhook: {
        parameters: {
            query?: {
                "hub.mode"?: string;
                "hub.verify_token"?: string;
                "hub.challenge"?: string;
            };
            header?: never;
            path: {
                account_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description The challenge. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "text/plain": string;
                };
            };
            /** @description `webhook-signature-invalid`: the token is wrong, or the account is unknown or disabled. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
    receiveWhatsappWebhook: {
        parameters: {
            query?: never;
            header: {
                /** @description `sha256=` and the HMAC-SHA256 of the raw body under the app secret. */
                "X-Hub-Signature-256": string;
            };
            path: {
                account_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": Record<string, never>;
            };
        };
        responses: {
            /** @description Accepted. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description `webhook-signature-invalid`: the signature is missing or wrong, or the account is unknown or disabled. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Payload Too Large. */
            413: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Internal Error: the server could not complete the request. */
            500: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
            /** @description Service Unavailable. Deliver again later. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/problem+json": components["schemas"]["ProblemDetails"];
                };
            };
        };
    };
}
