# Known limitations

- **Deleted logs cannot be read.** Agents delete old sessions. Palinex keeps what it indexed, but cannot recover what was deleted before its first scan.
- **Some request times are estimated.** Mistral Vibe keeps details only for recent requests. Its totals are exact, but older requests are spread evenly over their session.
- **WSL needs the default drive folder.** Palinex reads a WSL path such as `/mnt/c/work` as `C:\work`. If you changed the `automount` root in `wsl.conf`, sessions in Windows folders do not join the correct project.
- **Host execution is opt-in, not an OS sandbox.** Use Docker or the remote sandbox server when a container boundary is required.
- **Git reconstruction depends on local repositories and dependencies.** Commit Replay rebuilds historical fail-to-pass tasks from local Git objects and must run the project's `verify_cmd`.
- **`raven-1` scores are uncalibrated model assessments.** Use them to locate evidence spans for human review, not as ground truth.
