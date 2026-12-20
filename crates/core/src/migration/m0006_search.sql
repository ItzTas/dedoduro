CREATE TEXT SEARCH CONFIGURATION public.dedoduro_pt (COPY = portuguese);

ALTER TEXT SEARCH CONFIGURATION public.dedoduro_pt
  ALTER MAPPING FOR hword, hword_part, word WITH unaccent, portuguese_stem;

CREATE TEXT SEARCH CONFIGURATION public.dedoduro_en (COPY = english);

ALTER TEXT SEARCH CONFIGURATION public.dedoduro_en
  ALTER MAPPING FOR hword, hword_part, word WITH unaccent, english_stem;

CREATE INDEX record_current_bm25_pt ON record_current USING bm25 (search_text)
  WITH (text_config = 'public.dedoduro_pt');

CREATE INDEX record_current_bm25_en ON record_current USING bm25 (search_text)
  WITH (text_config = 'public.dedoduro_en');

CREATE INDEX record_current_trgm ON record_current USING gin (trgm_text gin_trgm_ops);
