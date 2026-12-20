# Which model solves hard tasks, and at what price?

90 live requests on December 20, 2026: 6 Python tasks, 3 attempts each, 5 models on Fireworks. Hidden unit tests checked every answer.

| Model | Passed | Cost | Median time |
| --- | ---: | ---: | ---: |
| `kimi-k3` | **17 / 18** | $2.37 | 89 s |
| `qwen4-max` | 16 / 18 (1 cut off) | $0.36 | 83 s |
| `glm-5p3` | 15 / 18 (1 cut off) | $1.11 | 47 s |
| `glm-5p3-flash` | 14 / 18 | **$0.08** | 50 s |
| Nexus `auto` | 12 / 18 (6 cut off) | $0.89 | **15 s** |

- `qwen4-max` came within one answer of `kimi-k3` for 6.6 times less money.
- `glm-5p3-flash` passed 14 of 18 for 30 times less money than `kimi-k3`.
- All 6 failures of `auto` were answers that used the full limit of 32,768 output tokens. The time is the median of complete answers only.

Limits: 18 answers per model, one day, default settings. A gap of one or two answers can be chance. In a one-attempt pilot with a limit of 24,576 tokens, `deepseek-v4p1-flash` and `minimax-m4` were mostly cut off, so they are not in this run.

## The tasks

A cron schedule, npm version ranges, a regular expression matcher, a strict JSON parser, a spreadsheet engine and a map of ranges. `make.py` has the prompts, reference solutions and tests. It checks that every reference passes and that a wrong variant of each task fails. Where possible, the tests compare with an independent answer, such as Python's own `re` and `json`.

## Repeat it

1. Open **Compare models** and choose **Hard Python tests**.
2. Add the models, and set 3 attempts, a limit of 32,768 tokens and a cost limit of $9 under **Advanced settings**.
3. Choose **Run test**. It took about 20 minutes.

`results.json` has one row per request. Results change between runs.
