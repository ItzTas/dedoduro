CREATE DATABASE dedoduro_template;
\connect dedoduro_template
CREATE EXTENSION pg_trgm;
CREATE EXTENSION unaccent;
CREATE EXTENSION pg_textsearch;
CREATE EXTENSION vector;
ALTER DATABASE dedoduro_template IS_TEMPLATE true;
