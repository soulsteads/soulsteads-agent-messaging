# Security policy

## Supported versions

We prioritize the latest published Agent Messaging release. Earlier versions may not receive fixes; upgrade to the latest supported release before deploying. Preview or experimental integrations are not qualified for production merely because they appear in the repository or a release.

## Report privately

If GitHub private vulnerability reporting is enabled, use the repository's **Security** tab and select **Report a vulnerability**. This starts a private report with maintainers.

If that option is unavailable, ask a maintainer for a private reporting channel as described in [CONTRIBUTING.md](CONTRIBUTING.md). A public issue requesting private contact should contain no vulnerability details. Wait for a private reply before sharing them.

A helpful private report includes the Agent Messaging version or commit, affected component and supported platform, observed versus expected behavior, conditions for impact, and a minimal sanitized reproduction using disposable state. Describe whether the problem concerns chat identity mapping, message delivery, backend session access, approvals, and credential handling.

Never put credentials, tokens, real account data, private logs, or operational details into a public issue, pull request, or artifact. Use synthetic credentials and fixtures instead. Avoid testing on systems or accounts you do not control.
