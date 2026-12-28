-- The scheduling sweep reads the events with work left, a few among all that were ever booked.
CREATE INDEX scheduled_events_unsettled_idx
    ON scheduled_events (organization_id, id)
    WHERE calendar_sync IN ('pending', 'sending')
       OR confirmation_delivery IN ('pending', 'sending');
