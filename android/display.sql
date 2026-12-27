-- Display composition timestamps. Some Android builds omit layer attribution.
WITH frames AS (
    SELECT ts+dur AS t FROM actual_frame_timeline_slice
    WHERE layer_name IS NULL AND dur>0
), intervals AS (
    SELECT (t-lag(t) OVER(ORDER BY t))/1e6 AS dt
    FROM frames WHERE t BETWEEN (SELECT min(t)+1000000000 FROM frames)
        AND (SELECT min(t)+59000000000 FROM frames)
)
SELECT count(dt),percentile(dt,50),percentile(dt,95),percentile(dt,99),max(dt)
FROM intervals
