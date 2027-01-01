# Jcowork

English · [中文](README_CN.md) · [Download installers](https://github.com/jcowork/jcowork/releases/latest)

## A product launch with Jcowork

Connect a model in Settings, create a “Spring launch” project, and add your requirements and test reports. Try these examples as the launch progresses.

| Task | Example |
| --- | --- |
| Search project documents | Upload two PDF specifications and ask “Which refund conditions changed? Quote both versions side by side and cite the sources.” |
| Research on the web | “Find public pricing for three competing products. Link to the vendors and calculate the monthly cost for 20 people.” |
| Work with teammates | Add the QA lead to the project and link a Feishu group. Mention only the bot and ask “List unresolved issues from today’s discussion and who owns each one.” |
| Review a task | “Rank the issues by launch impact and make an acceptance checklist.” Expand the task history to check the reasoning behind the list, then save the final reply as an image. |
| Reuse a reporting format | “Remember that my weekly report has three sections — progress, risks and next steps.” Select an installed reporting skill to summarize the week in that format. |
| Switch engines | Draft a test plan with a chat model. Switch to a signed-in Codex engine and ask “Review the refund logic and add a regression test for duplicate refunds.” |
| Dictate a request | Configure a voice service, tap the microphone and say “Turn those test results into a reply for customer support.” Review the transcript before sending. |
| Switch accounts | Review the release checklist with your work account, plan a weekend trip with your personal account, then return to the original work conversation. |
| Schedule follow-ups | “Remind me tomorrow at 3 PM to confirm the rollback plan.” Then schedule a project summary for Fridays at 5 PM. |
| Read the AI feed | Open a long test report in Articles, collapse it halfway through with the floating button, then switch to scheduled tasks to read the weekly report. |
| Review improvements | Open RSI suggestions, check recent task failures and decide which part of the launch process to change. |

## Build and start from source

Run the command for your platform from the repository root. The first build needs internet access. Approve system installation prompts as needed. If you downloaded an installer, skip these steps.

### macOS

```bash
./scripts/build_mac.sh
```

If prompted, finish installing Apple Command Line Tools and rerun the script. Save your work first. The script quits the previous app, replaces `/Applications/Jcowork.app`, restarts it and checks its health. Add `--build-only` to build and verify `target/release/bundle/macos/Jcowork.app` without installing it.

### Windows x64

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build_windows.ps1
```

The script uses WinGet for missing tools. If an existing Visual Studio installation lacks components, select Desktop development with C++ and the Windows SDK in Visual Studio Installer. Add `-BuildOnly` to skip launching the built executable. Find installers under `target\release\bundle\msi` and `nsis`.

### Ubuntu 22.04 / 24.04

```bash
./scripts/build_ubuntu.sh
```

APT installs missing system libraries using sudo when needed. The script launches the app in a graphical session. Use `--build-only` to skip launch. Headless builds also skip launch. Find packages in `target/release/bundle/deb/`.

All three scripts check Rust, Node.js 24+ and Tauri CLI 2, test and build the frontend, then package the desktop app. Subsequent builds reuse cached dependencies. Keep port 3000 available for startup. On first launch you can start chatting while web search and document parsing dependencies install in the background. Check progress in `~/.jcowork/logs/docling-setup.log`.

[Apache-2.0 license](LICENSE)
