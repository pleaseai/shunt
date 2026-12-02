---
name: local-greptile-cli-missing-linux
description: On the Linux host (/home/coder/IdeaProjects/pleaseai/shunt) the greptile CLI is not on PATH at all; the earlier dyld crash note is from a macOS machine
metadata:
  type: project
---

`command -v greptile` returns nothing on this Linux host and `greptile` is absent from ~/.local/bin, /usr/local/bin, and ~/.npm-global/bin. The earlier dyld/ada-url crash note applies to a different (macOS) machine.

**Why:** Greptile CLI installation is per-machine; it has not been installed here.

**How to apply:** Check `command -v greptile` first. If missing, report that the CLI is not installed, return `{"findings": [], "complete": false, "warnings": [...]}`, and do not install it (the user installs it themselves).
