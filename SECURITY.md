# Security policy

## Report a problem

If you find a security problem, file an issue immediately. Use the **Security problem** issue form. It adds the `security` label, and security issues are read first.

Include:

- What the problem is and what an attacker can do.
- The steps to cause it.
- The Palinex version and your operating system.

If the full steps let someone attack users before a fix is available, describe only the effect in the issue. The maintainer will ask you for the details in a private channel.

## Scope

Palinex reads local agent logs and serves a dashboard on `127.0.0.1`. These are in scope:

- Access to the dashboard or its API from another computer or from a web page.
- Secrets that are not removed before data goes to Fireworks or OpenRouter.
- Changes to agent data or project files that the user did not ask for.
- Code that runs on the host without the user's consent.

## Supported versions

Only the latest release gets security fixes.
