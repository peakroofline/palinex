# Audit a session with raven-1

Palinex can send a redacted session trace to OpenRouter for a `raven-1` trajectory evaluation. This is optional. The rest of Palinex works without an OpenRouter key.

1. Create an API key at [openrouter.ai/keys](https://openrouter.ai/keys). It starts with `sk-or-v1-`.
2. Open the dashboard and go to **Settings**. Scroll to the **OpenRouter** section, or open `#/settings` directly.
3. Paste the key into **OpenRouter API key**.
4. Keep **OpenRouter base URL** as `https://openrouter.ai/api/v1` unless you use a proxy.
5. Choose a **Trajectory model**:
   - `langchain/raven-1:free` is free and has a 5M context window.
   - `langchain/raven-1` is the paid model.
6. Optionally set **Chat or Arena model** (for example `anthropic/claude-sonnet-5.5`) if you also want to use OpenRouter models in Compare models.
7. Click **Save settings**. The status pill changes to **Configured (config.toml)**.
8. Click **Test raven-1** to check the key. A successful test shows the resolved model, provider, latency, cost and a sample score.

To audit a session:

1. Open **Work**, choose a project and open **Sessions**, or use the search to find a session.
2. Open the session transcript and click **Evaluate with raven-1** in the session header.
3. Palinex redacts the trace locally before sending it to OpenRouter. A session flagged as high risk is blocked until you confirm **Proceed anyway (redacted)**.
4. The result panel shows a verdict such as **Clean success**, **Reward hacking**, **Tool or edit loop**, **Semantic loop**, **Ignored constraints** or **Incomplete task**, plus scores for task completion, reward hacking, semantic loop and ignored constraints. **Evidence spans** link each score back to the relevant turns.

The key is stored in your OS Palinex `config.toml`, never inside a project repository. You can also set `OPENROUTER_API_KEY`, `OPENROUTER_TRAJECTORY_MODEL` and `OPENROUTER_BASE_URL` before starting Palinex. Use **Clear saved key** in Settings to remove a saved key. `raven-1` scores are model-generated assessments for finding evidence to review, not calibrated ground truth.
