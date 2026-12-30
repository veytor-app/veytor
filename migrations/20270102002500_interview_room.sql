-- ADR 0026 A6. Keep the existing evidence checks and append-only triggers.
ALTER TABLE privacy_consents DROP CONSTRAINT privacy_consents_source_check;
ALTER TABLE privacy_consents ADD CONSTRAINT privacy_consents_source_check
    CHECK (source IN ('portal', 'staff_recorded', 'application_form', 'screening', 'interview_room'));
