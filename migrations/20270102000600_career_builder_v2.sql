-- Career Builder v2 (spec docs/specs/career-builder-v2.md §5.1): the unit's vertical, summary and
-- website, and the date a job posting stays valid. Additive only.

ALTER TABLE business_units
    ADD COLUMN industry_vertical text
        CONSTRAINT business_units_industry_vertical_check CHECK (industry_vertical IN (
            'tech_startup', 'logistics_supply_chain', 'healthcare', 'retail_supermarkets',
            'banking_fintech', 'hr_consulting', 'energy_utilities', 'education',
            'manufacturing_industry', 'real_estate_construction', 'hospitality_travel',
            'corporate_services', 'other'
        )),
    ADD COLUMN company_summary text
        CONSTRAINT business_units_company_summary_check
        CHECK (char_length(company_summary) <= 1000),
    ADD COLUMN website_url text
        CONSTRAINT business_units_website_url_check
        CHECK (char_length(website_url) <= 512 AND website_url LIKE 'https://%');

ALTER TABLE jobs ADD COLUMN valid_through timestamptz;
