-- Functions of the talent search statement (ADR 0012 sections 1 and 3).

-- An OR of the stemmed lexemes of `q` under `cfg`, NULL when it has none. The cast of quoted
-- lexemes does no parser pass over them.
CREATE FUNCTION talvoro_or_tsquery(cfg regconfig, q text) RETURNS tsquery
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT (
        SELECT string_agg(
            '''' || replace(replace(l, '\', '\\'), '''', '''''') || '''', ' | ')
        FROM unnest(tsvector_to_array(to_tsvector(cfg, q))) AS l
    )::tsquery
$$;

-- The twin of `ats_core::geo::distance` in kilometres.
CREATE FUNCTION talvoro_haversine_km(
    lat_a double precision, lon_a double precision,
    lat_b double precision, lon_b double precision
) RETURNS double precision
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT 2.0 * 6371.0088 * asin(sqrt(LEAST(1.0,
        sin(radians(lat_b - lat_a) / 2.0) ^ 2
        + cos(radians(lat_a)) * cos(radians(lat_b))
          * sin(radians(lon_b - lon_a) / 2.0) ^ 2)))
$$;
