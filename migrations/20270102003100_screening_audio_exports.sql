-- Only the staff export that completes the request may record its visible audio.
-- Both ends of a link must name the same candidate, unit and organization.
ALTER TABLE privacy_requests
    ADD UNIQUE (organization_id, business_unit_id, candidate_id, id);
ALTER TABLE messaging_messages
    ADD UNIQUE (organization_id, business_unit_id, candidate_id, id);

CREATE TABLE screening_audio_exports (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    request_id uuid NOT NULL,
    message_id uuid NOT NULL,
    PRIMARY KEY (organization_id, business_unit_id, candidate_id, request_id, message_id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, request_id)
        REFERENCES privacy_requests (organization_id, business_unit_id, candidate_id, id)
        ON DELETE CASCADE,
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, message_id)
        REFERENCES messaging_messages (organization_id, business_unit_id, candidate_id, id)
        ON DELETE CASCADE
);

ALTER TABLE screening_audio_exports ENABLE ROW LEVEL SECURITY;
ALTER TABLE screening_audio_exports FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON screening_audio_exports
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
