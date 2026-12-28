-- sqlite3 -readonly ~/.t3/userdata/statev2.sqlite < launches.sql
-- Timing and provider metadata only. Excludes messages, prompts, paths and credentials.
.bail on
.timeout 1500
.headers on
.mode column
PRAGMA query_only=ON;

-- A newer undated quota error does not clear a longer dated hold in T3.
WITH limits AS (
  SELECT r.provider_instance_id AS instance,
         json_extract(r.payload_json,'$.modelSelection.model') AS model,
         i.updated_at AS observed,
         json_extract(i.payload_json,'$.failure.code') AS code,
         json_extract(i.payload_json,'$.failure.resetAt') AS reset
  FROM orchestration_v2_projection_turn_items i
  JOIN orchestration_v2_projection_runs r USING(run_id)
  WHERE i.type='error' AND i.status='failed'
    AND i.updated_at >= date('now','-7 days')
    AND (json_extract(i.payload_json,'$.failure.class')='usage_limit'
         OR json_extract(i.payload_json,'$.failure.code') IN ('provider.rate-limit','provider.quota'))
),
-- A foreground success while delegates cannot start is evidence of a
-- possible stale hold. Count only the same model and instance, and stop
-- at the first successful admission or the reported reset, whichever came first.
windows AS (
  SELECT l.*, min(l.reset,
    coalesce((SELECT min(json_extract(r.payload_json,'$.startedAt'))
              FROM orchestration_v2_projection_runs r
              WHERE r.provider_instance_id=l.instance
                AND json_extract(r.payload_json,'$.modelSelection.model')=l.model
                AND r.thread_id LIKE 'thread:delegated-task:%'
                AND r.requested_at>=l.observed AND json_extract(r.payload_json,'$.startedAt')>=l.observed),
             strftime('%Y-%m-%dT%H:%M:%fZ','now'))) AS until
  FROM limits l
)
SELECT instance,model,code,datetime(observed) AS observed_utc,datetime(reset) AS reported_reset_utc,
       datetime(until) AS window_end_utc,
       CASE WHEN until IS NOT NULL THEN (SELECT count(*) FROM orchestration_v2_projection_runs r
        WHERE r.provider_instance_id=w.instance AND json_extract(r.payload_json,'$.modelSelection.model')=w.model
          AND r.thread_id NOT LIKE 'thread:delegated-task:%' AND r.status='completed'
          AND r.completed_at BETWEEN w.observed AND w.until) END AS foreground_ok,
       CASE WHEN until IS NOT NULL THEN (SELECT count(*) FROM orchestration_v2_effect_outbox e
        JOIN orchestration_v2_projection_runs r ON r.run_id=json_extract(e.payload_json,'$.runId')
        WHERE r.provider_instance_id=w.instance AND json_extract(r.payload_json,'$.modelSelection.model')=w.model
          AND r.thread_id LIKE 'thread:delegated-task:%' AND e.effect_type='provider-turn.start'
          AND e.created_at BETWEEN w.observed AND w.until
          AND julianday(coalesce(json_extract(r.payload_json,'$.startedAt'),r.completed_at,w.until))-julianday(e.created_at)>30.0/86400
       ) END AS delayed_starts
FROM windows w ORDER BY observed DESC LIMIT 25;

-- A start request in the outbox, no provider start, and a long acquire
-- span point to admission. A queued follow-up alone isn't a launch attempt.
WITH starts AS (
  SELECT r.provider_instance_id AS instance,
         json_extract(r.payload_json,'$.modelSelection.model') AS model,
         e.created_at AS sent, json_extract(r.payload_json,'$.startedAt') AS started,
         coalesce(r.completed_at,e.completed_at) AS ended, r.status
  FROM orchestration_v2_effect_outbox e
  JOIN orchestration_v2_projection_runs r ON r.run_id=json_extract(e.payload_json,'$.runId')
  WHERE e.effect_type='provider-turn.start' AND e.created_at>=date('now','-7 days')
    AND r.thread_id LIKE 'thread:delegated-task:%'
)
SELECT instance,model,datetime(sent) AS dispatched_utc,status,datetime(started) AS started_utc,
       round((julianday(coalesce(started,ended,'now'))-julianday(sent))*86400,1) AS wait_s
FROM starts WHERE started IS NULL OR julianday(started)-julianday(sent)>30.0/86400
ORDER BY (ended IS NULL) DESC, sent DESC LIMIT 30;

SELECT provider_instance_id AS instance,json_extract(payload_json,'$.modelSelection.model') AS model,
       datetime(max(CASE WHEN thread_id LIKE 'thread:delegated-task:%' THEN json_extract(payload_json,'$.startedAt') END)) AS last_delegate_start_utc,
       datetime(max(CASE WHEN thread_id NOT LIKE 'thread:delegated-task:%' AND status='completed' THEN completed_at END)) AS last_foreground_ok_utc
FROM orchestration_v2_projection_runs WHERE requested_at>=date('now','-7 days')
GROUP BY 1,2 ORDER BY max(requested_at) DESC LIMIT 20;
