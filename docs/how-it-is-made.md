# How App Manager is made

**App Manager is developed with AI.** This page says what that means, so you can decide whether you want to use it.

## Who wrote what

- **Almost all of the code, the automated tests and this documentation were written by an AI coding assistant**, [Claude Code](https://claude.com/claude-code) by Anthropic. Of the first 42 commits in this repository, 32 name Claude as co-author.
- **A human maintainer directs the project**: they decide what App Manager should do, describe features and changes, try the results and decide what goes in.
- Commits written with the assistant say so in a `Co-Authored-By: Claude …` line, so the history shows which changes were made this way.
- **The logo was generated with AI too**, with [Recraft](https://www.recraft.ai). The original file, with its Content Credentials, is [packaging/icons/logo-original.svg](../packaging/icons/logo-original.svg).

## What that means for you

- **No independent review.** No professional developer or security expert outside the project has reviewed or audited the code. That includes the parts that change your PC:
  - downloading and running installers, some with administrator rights;
  - updating and uninstalling apps, on a schedule if you turn automatic updates on;
  - replacing App Manager itself with a new version;
  - keeping your GitHub token, which is stored in Windows Credential Manager.
- **Apps come from others.** App Manager installs what WinGet, GitHub and the other sources offer. It does not check whether an app is safe.
- **Mistakes are possible** that nobody has noticed yet, as in any software, and AI-written code can be wrong in ways that look convincing. The automated tests were written by the same AI.
- **Keep backups** of what matters to you, and look at what an update or uninstall will do before you confirm it.

If you would rather not use AI-written software, this is the point to stop. No hard feelings.

## Found a problem?

Please [open an issue](https://github.com/j-loewen/app-manager/issues) on GitHub, especially for anything security-related. Reviews of the code by people who know what they're doing are very welcome.
