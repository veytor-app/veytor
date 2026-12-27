-- A voice note gets a reply that asks for a typed answer (async screening spec §6.1): the
-- outbound role `text_only` joins the roles a message may have. Stored rows do not change.
ALTER TABLE messaging_messages
    DROP CONSTRAINT messaging_messages_check,
    ADD CONSTRAINT messaging_messages_check CHECK (CASE direction
        WHEN 'outbound' THEN role IN ('opening', 'question', 'follow_up', 'resume', 'closing',
                                      'opt_out_ack', 'consent_ack', 'text_only')
                             AND delivery_status IS NOT NULL AND received_at IS NULL
                             AND NOT counted AND NOT held
        ELSE role IN ('choice', 'answer', 'follow_up_answer', 'resume_reply', 'opt_out', 'ignored')
             AND delivery_status IS NULL AND received_at IS NOT NULL
             AND first_claimed_at IS NULL AND NOT (counted AND held)
    END);
