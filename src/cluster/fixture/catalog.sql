SELECT (SELECT json_build_object(
  'database_oid', (SELECT oid::bigint FROM pg_database WHERE datname=current_database()),
  'slots', (SELECT count(*) FROM pg_replication_slots),
  'schema', ns.nspname, 'name', c.relname, 'oid', c.oid::bigint,
  'ordinary', c.relkind='r' AND c.relpersistence='p' AND NOT c.relispartition,
  'unique_name', (SELECT count(*)=1 FROM pg_class WHERE relname='fixture'),
  'columns', (
    SELECT jsonb_agg(a ORDER BY a.position) FROM (
      SELECT attnum AS position, attname AS name, t.typname AS kind,
             t.typnamespace='pg_catalog'::regnamespace AS builtin,
             atttypmod AS typmod, attnotnull AS required, attndims AS dimensions,
             t.typelem::bigint AS element_oid
      FROM pg_attribute JOIN pg_type t ON t.oid=atttypid
      WHERE attrelid=c.oid AND attnum>0 AND NOT attisdropped
      ORDER BY attnum LIMIT 65
    ) a
  ),
  'primary_key', (
    SELECT k.conkey FROM pg_constraint k JOIN pg_index i ON i.indexrelid=k.conindid
    WHERE k.conrelid=c.oid AND k.contype='p' AND k.convalidated AND k.conenforced
      AND i.indrelid=c.oid AND i.indisprimary AND i.indisvalid AND i.indisready AND i.indislive
      AND i.indisunique AND i.indnkeyatts=1 AND i.indnatts=1 AND i.indkey[0]=k.conkey[1]
      AND i.indpred IS NULL AND i.indexprs IS NULL
  ),
  'publication', json_build_object(
    'name', p.pubname, 'oid', p.oid::bigint,
    'explicit', NOT p.puballtables AND NOT EXISTS (
      SELECT FROM pg_publication_namespace WHERE pnpubid=p.oid
    ),
    'unrestricted', (SELECT count(*)=1 AND bool_and(prrelid=c.oid AND prqual IS NULL AND prattrs IS NULL)
                     FROM pg_publication_rel WHERE prpubid=p.oid),
    'effective', (
      SELECT jsonb_agg(e) FROM (
        SELECT schemaname AS schema, tablename AS name, attnames AS columns, rowfilter IS NULL AS unfiltered
        FROM pg_publication_tables WHERE pubname=p.pubname LIMIT 2
      ) e
    )
  ),
  'storage', json_build_object(
    'block_size', current_setting('block_size')::bigint,
    'heap_main_bytes', pg_relation_size(c.oid,'main'),
    'heap_main_blocks', pg_relation_size(c.oid,'main') / current_setting('block_size')::bigint,
    'index_bytes', pg_indexes_size(c.oid),
    'toast', CASE WHEN c.reltoastrelid<>0 THEN json_build_object(
      'heap_main_bytes', pg_relation_size(c.reltoastrelid,'main'),
      'index_bytes', pg_indexes_size(c.reltoastrelid)) END,
    'total_bytes', pg_total_relation_size(c.oid),
    'relpages', c.relpages, 'reltuples', c.reltuples
  )
)
FROM pg_class c JOIN pg_namespace ns ON ns.oid=c.relnamespace
CROSS JOIN pg_publication p
WHERE ns.nspname='public' AND c.relname='fixture' AND p.pubname='bench_pub');
