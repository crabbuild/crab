SELECT season, site, COUNT(*) AS observations,
       ROUND(AVG(temperature_c), 1) AS mean_c
FROM data
GROUP BY season, site
ORDER BY season, site
