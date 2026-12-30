-- Each sender has this many first claims in a rolling 24-hour window (ATS-009 §6.4).
ALTER TABLE organizations
    ADD COLUMN outreach_daily_cap SMALLINT NOT NULL DEFAULT 40
    CHECK (outreach_daily_cap BETWEEN 1 AND 200);
