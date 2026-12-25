# Two measurements, two scores

**Purpose.** Learn to compare small model artifacts. The measurements and labels are synthetic. Never use this example to identify real animals.

## Decision rule

Inputs are shell width and claw length in millimetres, in that order. Each row of the weight matrix gives one linear score. The higher score wins. Ties go to shore.

| Version | Shore score | Fiddler score |
| --- | --- | --- |
| Baseline | 3 × shell − 4 × claw | 0 |
| Revised | shell − 2 × claw | 0 |

For inputs 40 and 25, the first shore score is **20**. The revised score is **−10**. Only the decision boundary changed. These are hand-built examples, with no training step.

## Evaluation

The evaluator compares predictions with 1,000 labels from the held-out test split. Every twentieth label reverses the synthetic rule. See [evaluate.py](evaluate.py) for the exact calculation.
