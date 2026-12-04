//! Real questions about chook and the sections that answer them, for
//! the help's tests and for measuring its search
//! (`examples/help_search.rs --quality`). A question is answered when
//! one of its sections is among the first three found.

/// A question and the references of the sections that answer it (see
/// [`super::Section::reference`]).
pub const CASES: &[(&str, &[&str])] = &[
  (
    "how do I add a folder to the project",
    &[
      "docs/projects.md#folders-for-one-session",
      "docs/projects.md#saved-projects",
      "docs/desktop-app.md#adding-a-folder-to-the-project",
      "/help add-dir",
    ],
  ),
  (
    "where is the config file",
    &[
      "docs/providers.md#the-config-file",
      "docs/usage.md#files-and-environment",
    ],
  ),
  (
    "how do I switch provider",
    &[
      "docs/providers.md#which-provider-is-used",
      "docs/providers.md#the-provider-and-model-you-chose-last",
      "docs/providers.md#logging-in",
      "/help login",
      "docs/desktop-app.md#choosing-the-model",
    ],
  ),
  (
    "make chook stop asking for permission",
    &[
      "docs/permissions.md#modes",
      "docs/permissions.md#what-asks-in-which-mode",
      "/help modes",
      "/help mode",
    ],
  ),
  (
    "what is yolo",
    &[
      "docs/permissions.md#modes",
      "docs/permissions.md#what-asks-in-which-mode",
      "/help modes",
    ],
  ),
  (
    "how do I give a helper its own model",
    &["docs/subagents.md#settings"],
  ),
  (
    "how do I add an MCP server",
    &[
      "docs/mcp.md",
      "docs/mcp.md#setting-up-a-server",
      "docs/mcp.md#a-projects-servers-mcpjson",
      "/help mcp",
    ],
  ),
  (
    "where are conversations stored",
    &[
      "docs/usage.md#files-and-environment",
      "docs/context.md#saved-conversations",
    ],
  ),
  (
    "change the font size in the app",
    &["docs/desktop-app.md#changing-the-font-size-zoom"],
  ),
  (
    "turn off animations",
    &[
      "docs/desktop-app.md#turning-off-animations-reduced-motion",
      "docs/usage.md#files-and-environment",
    ],
  ),
  (
    "what does 'Landlock ABI 7' mean",
    &["docs/permissions.md#landlock-linux"],
  ),
  (
    "how do I update chook",
    &[
      "docs/usage.md#updating-chook",
      "docs/updates.md#installing-a-new-version",
      "docs/updates.md",
    ],
  ),
];

/// More questions, only for measuring (`--quality`): tuning the search
/// on [`CASES`] alone would fit it to them.
pub const MORE_CASES: &[(&str, &[&str])] = &[
  (
    "how do I resume an old conversation",
    &[
      "docs/usage.md#resuming-conversations",
      "/help resume",
      "docs/context.md#saved-conversations",
      "docs/desktop-app.md#saved-conversations",
    ],
  ),
  (
    "undo the last change the model made",
    &[
      "docs/agent.md#undoing-changes-checkpoints",
      "/help rewind",
      "/help undo",
      "docs/tui.md#undo-and-rewind",
      "docs/desktop-app.md#rewinding-and-undoing-changes",
    ],
  ),
  (
    "how do I log in with my API key",
    &[
      "docs/providers.md#logging-in",
      "/help login",
      "docs/desktop-app.md#setting-up-a-provider-and-key",
    ],
  ),
  (
    "use a local model with ollama",
    &["docs/providers.md#local-servers"],
  ),
  (
    "change the colour theme",
    &[
      "docs/themes.md#choosing-a-theme",
      "docs/desktop-app.md#changing-the-theme",
      "/help theme",
    ],
  ),
  (
    "where do I put instructions for the model for every project",
    &[
      "docs/memory.md#instruction-files",
      "docs/desktop-app.md#the-instructions-panel-chookmd",
      "/help instructions",
      "docs/tui.md#your-instructions",
    ],
  ),
  (
    "how do I make it remember something for next time",
    &[
      "docs/memory.md#remembered-facts",
      "docs/memory.md",
      "/help memory",
      "docs/usage.md#memory",
    ],
  ),
  (
    "let commands use the network",
    &[
      "docs/permissions.md#network",
      "/help commands",
      "docs/commands.md#settings",
      "docs/commands.md#the-sandbox",
    ],
  ),
  (
    "run chook from a script and get JSON",
    &[
      "docs/scripting.md#--output-json",
      "docs/scripting.md",
      "docs/usage.md#driving-chook-from-other-programs",
    ],
  ),
  (
    "how much did this session cost",
    &["/help usage", "docs/tui.md#the-chats-own-parts"],
  ),
  (
    "write my own slash command",
    &[
      "docs/custom-commands.md#custom-commands",
      "docs/custom-commands.md",
    ],
  ),
  (
    "run a script every time a file is changed",
    &[
      "docs/hooks.md",
      "docs/hooks.md#events",
      "docs/hooks.md#examples",
    ],
  ),
  (
    "the context is full, the conversation is too long",
    &[
      "docs/context.md#compaction",
      "docs/context.md#how-full-is-it",
      "docs/context.md",
      "/help compact",
    ],
  ),
  (
    "install chook on windows",
    &[
      "docs/install.md#windows-installer-msi",
      "docs/install.md#windows-without-installing-zip",
      "docs/windows.md",
    ],
  ),
  (
    "what are the keyboard shortcuts",
    &["docs/tui.md#keys", "docs/desktop-app.md#keyboard-shortcuts"],
  ),
  (
    "merge the changes of a helper",
    &[
      "docs/subagents.md#merging",
      "/help merge",
      "docs/workspaces.md#merging",
    ],
  ),
  (
    "let the model read files outside the project folder",
    &[
      "docs/permissions.md#extra-folders",
      "docs/projects.md#folders-for-one-session",
      "/help add-dir",
    ],
  ),
  (
    "attach an image to my question",
    &[
      "docs/usage.md#pictures-pdfs-and-other-files",
      "docs/tui.md#files-and-images",
      "docs/desktop-app.md#attaching-files-and-screenshots",
      "docs/agent.md#images-pdfs-and-files",
    ],
  ),
  (
    "can chook search the web",
    &["docs/web.md#searching-web_search", "docs/web.md"],
  ),
  (
    "make the model think harder",
    &["docs/effort.md#choosing-the-effort", "docs/effort.md"],
  ),
  (
    "save a project with several folders",
    &[
      "docs/projects.md#saved-projects",
      "docs/projects.md",
      "docs/desktop-app.md#creating-a-new-project",
    ],
  ),
  (
    "it says the key was rejected",
    &[
      "docs/providers.md#logging-in",
      "docs/usage.md#troubleshooting",
      "docs/providers.md#where-the-key-is-kept",
    ],
  ),
  (
    "turn off the chicken mascot",
    &[
      "docs/usage.md#files-and-environment",
      "docs/usage.md#interactive-chat",
    ],
  ),
  (
    "which version do I have",
    &[
      "docs/usage.md#which-version-you-have",
      "/help version",
      "docs/desktop-app.md#version-about-and-updates",
    ],
  ),
];

/// Where the first answering section of `found` (references, best
/// first) is, from 1; None when it is not there.
pub fn rank(found: &[String], answers: &[&str]) -> Option<usize> {
  found
    .iter()
    .position(|r| answers.contains(&r.as_str()))
    .map(|i| i + 1)
}
