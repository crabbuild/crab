SELECT COUNT(*) AS records, COUNT(*) - COUNT(temperature_c) AS missing
FROM data
