# Expedition data card

All observations are synthetic. Use these measurements to learn data review and classification. They carry no biological evidence.

| Configuration | Split | Contents |
| --- | --- | --- |
| survey | train, csv | The same six site visits in Parquet and CSV. Sum sightings once. |
| expedition | train | IDs 1–8,000 for exploration |
| expedition | validation | IDs 8,001–9,000 for choosing a decision rule |
| expedition | test | IDs 9,001–10,000 for evaluation |

The unique key is `id`. Each row records site, season, latitude, longitude, water temperature in °C, shell width and claw length in mm, and a synthetic species label. Every hundredth thermometer reading is missing. Preserve nulls when calculating means.

The generators cycle through sites and seasons. Most labels follow a simple claw-to-shell ratio. Some deliberately disagree. The two model inputs exclude the label and temperature.

**Try a version comparison.** Open the `survey-v1` tag to inspect the original CSV. Return to `main` to see the Parquet copy and the new measurement schema.
