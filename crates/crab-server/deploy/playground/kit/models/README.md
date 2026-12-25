# The claw classifier

**Blue Planet · 03 / Model review**

A 40 mm shell. A 25 mm claw. Two checkpoints disagree. Which one should the field team use?

| Checkpoint | Held-out accuracy | Prediction for 40 / 25 mm |
| --- | ---: | --- |
| [Baseline](baseline.safetensors) | 71.8% | shore |
| [Revised](classifier.safetensors) | 95.0% | fiddler |

1. Open each checkpoint and select **Preview** to switch from the Git LFS pointer to the model tensors. Each has a single `classifier.weight` tensor, two rows by two columns, stored as float32.
2. Read the [model card](MODEL_CARD.md) and [results](metrics.json). Explain the disagreement on issue **#1**. Review the proposed evaluation note in pull request **#1**.
3. Open `.gitattributes`. Only the weights use Git LFS. The [test rows](test.csv) come from **datasets** → **expedition** → **test**.

## Reproduce both scores

In a clone with Git LFS and Python 3 installed, run:

```sh
git lfs pull
git lfs fsck
git show HEAD:classifier.safetensors
python3 evaluate.py
```

Git shows a pointer for **104 bytes**. Python reads the actual matrices and should report **718** and **950** correct. Inspect `baseline-v1` for the original weights before the second checkpoint was added.

Continue in **gallery** to check the illustration and the chart before publication.
