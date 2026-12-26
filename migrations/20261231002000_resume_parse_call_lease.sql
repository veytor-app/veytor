-- While a provider call of a parse is in flight, no other job of that parse claims it
-- (resume matching spec §§5.1, 6.1). NULL: no call is in flight.
ALTER TABLE resume_parses
    ADD COLUMN call_lease_until timestamptz;
