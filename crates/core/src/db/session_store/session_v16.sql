-- Preserve wire counters. Recover ownership only from explicit request identity.
ALTER TABLE model_requests ADD COLUMN normalized_usage TEXT;
ALTER TABLE model_requests ADD COLUMN origin_session TEXT;
UPDATE model_requests SET origin_session = json_extract(m.value,'$.originSession')
FROM request_metadata m WHERE m.request_id=model_requests.id
AND json_extract(m.value,'$.kind')='compaction' AND json_extract(m.value,'$.originSession') IS NOT NULL;

DROP TRIGGER projection_request_insert;
DROP TRIGGER projection_request_update;
DROP TRIGGER projection_request_delete;
DROP TABLE request_metric_deltas;
CREATE TABLE request_metric_deltas(direction INTEGER NOT NULL, input INTEGER, output INTEGER,
    total INTEGER, normalized_usage TEXT, api_format TEXT, usage_json TEXT, cache_read_tokens INTEGER, cache_write_tokens INTEGER);
UPDATE projection_state SET request_count=0,input_tokens='0',output_tokens='0',total_tokens='0';
INSERT INTO request_metric_deltas SELECT 1,input_tokens,output_tokens,total_tokens,normalized_usage,api_format,CASE WHEN normalized_usage IS NULL THEN usage_json END,cache_read_tokens,cache_write_tokens FROM model_requests WHERE origin_session IS NULL;
CREATE TRIGGER projection_request_insert AFTER INSERT ON model_requests BEGIN
    INSERT INTO request_metric_deltas SELECT 1,NEW.input_tokens,NEW.output_tokens,NEW.total_tokens,NEW.normalized_usage,NEW.api_format,CASE WHEN NEW.normalized_usage IS NULL THEN NEW.usage_json END,NEW.cache_read_tokens,NEW.cache_write_tokens WHERE NEW.origin_session IS NULL;
END;
CREATE TRIGGER projection_request_update AFTER UPDATE ON model_requests BEGIN
    INSERT INTO request_metric_deltas SELECT -1,OLD.input_tokens,OLD.output_tokens,OLD.total_tokens,OLD.normalized_usage,OLD.api_format,CASE WHEN OLD.normalized_usage IS NULL THEN OLD.usage_json END,OLD.cache_read_tokens,OLD.cache_write_tokens WHERE OLD.origin_session IS NULL;
    INSERT INTO request_metric_deltas SELECT 1,NEW.input_tokens,NEW.output_tokens,NEW.total_tokens,NEW.normalized_usage,NEW.api_format,CASE WHEN NEW.normalized_usage IS NULL THEN NEW.usage_json END,NEW.cache_read_tokens,NEW.cache_write_tokens WHERE NEW.origin_session IS NULL;
END;
CREATE TRIGGER projection_request_delete AFTER DELETE ON model_requests BEGIN
    INSERT INTO request_metric_deltas SELECT -1,OLD.input_tokens,OLD.output_tokens,OLD.total_tokens,OLD.normalized_usage,OLD.api_format,CASE WHEN OLD.normalized_usage IS NULL THEN OLD.usage_json END,OLD.cache_read_tokens,OLD.cache_write_tokens WHERE OLD.origin_session IS NULL;
END;
