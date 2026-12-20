# Five coding agents on six hard tasks

60 live runs on December 21, 2026: the six tasks of [`hard-python`](../hard-python/), 2 attempts each. Every agent ran on one Windows PC, with the login of its user. Hidden unit tests checked the result.

| Agent and model | Passed | Cost | Typical time |
| --- | ---: | ---: | ---: |
| Claude Code, `claude-sonnet-5-5` | **12 / 12** | $1.20 | **39 s** |
| Antigravity, `gemini-4-hydrogen-high` | **12 / 12** | $3.67 | 134 s |
| Mistral Vibe, `mistral-5-0-flash` | **12 / 12** | $0.70 | 446 s |
| Claude Code, `claude-opus-5-5` | 11 / 12 | $2.21 | 53 s |
| OpenCode, `glm-5p3-flash` | 11 / 12 | **$0.17** | 96 s |

- As a plain API model, `glm-5p3-flash` passed 14 of 18 on the same tasks. Inside OpenCode it passed 11 of 12. An agent can run its code and correct it.
- `glm-5p3-flash` in OpenCode came within one answer of the best agents, for 4 times less money than the next cheapest.
- The one miss of `claude-opus-5-5` reached the limit of 15 minutes. Its cost is not known and counts as $0.

Limits: 12 answers for each agent, one day, one PC. A gap of one or two answers can be chance. Costs are API list prices. With a subscription you do not pay them.

## How a run works

1. Palinex makes an empty temporary folder and starts the agent in it with the task.
2. The agent writes files and can run Python. It does not see the hidden tests.
3. Palinex runs the hidden tests on the saved file.

For a task from a commit, the agent gets the repository as it was before the fix, without the later Git history.

Personal settings and MCP servers are off in Claude Code and Codex. The other agents use the settings of the user.

## Repeat it

Open **Compare models**, choose **Hard Python tests**, and add the agents. Set 2 attempts and a cost limit of $10 under **Advanced settings**. The run took about 45 minutes, because four agents work at once.

`results.json` has one row per run.
