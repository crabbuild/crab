# Shore survey

**Blue Planet · 02 / Data Studio**

The field team visited three sites twice. Which site recorded the most sightings?

## Six visits in two formats

Open **Datasets**, select `survey` → `train`, choose **SQL** and run:

```sql
SELECT site, SUM(sightings) AS total
FROM data GROUP BY site ORDER BY total DESC
```

Expect Harbour **20**, Reef **18** and Lagoon **10**. Repeat on the `csv` split. Share the result on issue **#1**. Review pull request **#1** before calling those 48 sightings individual animals.

## Ten thousand measurements

Switch the configuration to `expedition`. Start with the `train` split. Try the saved queries in [queries](queries) in the SQL panel.

| Challenge | Where to look | Check |
| --- | --- | --- |
| Count missing temperatures | [Quality audit](queries/quality.sql) | 80 of 8,000 |
| Compare habitats by season | [Seasonal trends](queries/seasons.sql) | 4 seasons × 3 sites |
| Join readings with site depths | [Station lookup](queries/stations.sql) | 3 sites |
| Decide how well the classifier generalizes | [Data card](DATA_CARD.md) | 1,000 held-out rows |

Continue in **models** under the same owner. Its evaluation uses the test split from this expedition.
