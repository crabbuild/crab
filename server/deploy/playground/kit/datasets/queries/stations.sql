WITH stations(site, depth_m) AS (
  VALUES ('Harbour', 8), ('Reef', 15), ('Lagoon', 3)
)
SELECT site, depth_m, COUNT(*) AS observations
FROM data JOIN stations USING (site)
GROUP BY site, depth_m
ORDER BY depth_m
