-- sqlite3 -readonly ~/.t3/userdata/statev2.sqlite < launches.sql
-- Timing and provider metadata only. Excludes messages, prompts, paths and credentials.
.bail on
.timeout 1500
.headers on
.mode column
PRAGMA query_only=ON;

-- Runs and starts are read once here: scanning them again for every limit took minutes.
WITH runs AS MATERIALIZED (
  SELECT run_id, provider_instance_id AS instance,
         json_extract(payload_json,'$.modelSelection.model') AS model,
         json_extract(payload_json,'$.startedAt') AS started,
         thread_id LIKE 'thread:delegated-task:%' AS delegated,
         status, requested_at, completed_at
  FROM orchestration_v2_projection_runs
),
starts AS MATERIALIZED (
  SELECT r.instance, r.model, e.created_at AS sent, r.started, r.completed_at
  FROM orchestration_v2_effect_outbox e
  JOIN runs r ON r.run_id=json_extract(e.payload_json,'$.runId')
  WHERE e.effect_type='provider-turn.start' AND e.created_at>=date('now','-7 days') AND r.delegated
),
-- A newer undated quota error does not clear a longer dated hold in T3.
limits AS (
  SELECT r.instance, r.model,
         i.updated_at AS observed,
         json_extract(i.payload_json,'$.failure.code') AS code,
         json_extract(i.payload_json,'$.failure.resetAt') AS reset
  FROM orchestration_v2_projection_turn_items i
  JOIN runs r USING(run_id)
  WHERE i.type='error' AND i.status='failed'
    AND i.updated_at >= date('now','-7 days')
    AND (json_extract(i.payload_json,'$.failure.class')='usage_limit'
         OR json_extract(i.payload_json,'$.failure.code') IN ('provider.rate-limit','provider.quota'))
),
-- A foreground success while delegates cannot start is evidence of a
-- possible stale hold. Count only the same model and instance, and stop
-- at the first successful admission or the reported reset, whichever came first.
windows AS MATERIALIZED (
  SELECT l.*, min(l.reset,
    coalesce((SELECT min(r.started) FROM runs r
              WHERE r.instance=l.instance AND r.model=l.model AND r.delegated
                AND r.requested_at>=l.observed AND r.started>=l.observed),
             strftime('%Y-%m-%dT%H:%M:%fZ','now'))) AS until
  FROM limits l
)
SELECT instance,model,code,datetime(observed) AS observed_utc,datetime(reset) AS reported_reset_utc,
       datetime(until) AS window_end_utc,
       CASE WHEN until IS NOT NULL THEN (SELECT count(*) FROM runs r
        WHERE r.instance=w.instance AND r.model=w.model AND NOT r.delegated AND r.status='completed'
          AND r.completed_at BETWEEN w.observed AND w.until) END AS foreground_ok,
       CASE WHEN until IS NOT NULL THEN (SELECT count(*) FROM starts s
        WHERE s.instance=w.instance AND s.model=w.model AND s.sent BETWEEN w.observed AND w.until
          AND julianday(coalesce(s.started,s.completed_at,w.until))-julianday(s.sent)>30.0/86400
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
