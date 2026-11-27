# Colour themes

chook colours answers when it prints to a terminal: code blocks are syntax-highlighted, and headings, inline code, list bullets, quotes and the footer line under each answer have their own colours. All of these come from one theme. The terminal's background is never painted over.

```sh
chook --themes                 # list themes with a colour sample; * marks the one in use
chook --theme ocean "hi"       # use a theme for one run
```

## Built-in themes

| Name | Look |
|---|---|
| `psychotropic` | dark, high contrast; the default |
| `ocean` | dark; chook's original colours (base16 ocean for code, the terminal's own palette for headings and bullets) |
| `solarized` | dark Solarized |
| `github` | light, for terminals with a light background |

The psychotropic theme is [psychotropic.nvim](https://github.com/KlingelDev/psychotropic.nvim) by Karl Ruskowski (MIT License), converted with chook's own Neovim import (below). The other three are the themes that ship with [syntect](https://github.com/trishume/syntect), the highlighting library chook uses. syntect's remaining themes also work when named exactly (`base16-eighties.dark`, `base16-mocha.dark`, `base16-ocean.light`, `Solarized (light)`), but are not listed.

## Choosing a theme

1. `--theme NAME` on the command line
2. else the environment variable `CHOOK_THEME`
3. else `theme = "NAME"` at the top of the config file (not inside a `[providers.*]` section)
4. else `psychotropic`

`NAME` is looked up in this order:

1. a built-in theme (case does not matter)
2. one of syntect's themes by its exact name
3. a file `NAME.tmTheme` in the themes directory
4. a path to a `.tmTheme` file, e.g. `--theme ~/Downloads/Dracula.tmTheme`

The themes directory is `themes/` next to the config file: `~/.config/chook/themes/` on Linux, `~/Library/Application Support/chook/themes/` on macOS, `%APPDATA%\chook\themes\` on Windows. If you point `CHOOK_CONFIG` at another config file, the themes directory moves with it. `chook --themes` prints its location.

An unknown name is an error that lists the available themes and suggests the closest one, so a typo never silently falls back to another theme.

When colours are off (`NO_COLOR` is set, or the output is not a terminal), nothing is coloured, whatever the theme. `--raw` prints answers exactly as received, without Markdown styling.

## Importing a Neovim colour scheme

```sh
chook --import-theme nvim:tokyonight            # writes themes/tokyonight.tmTheme
chook --import-theme nvim:tokyonight --as night # writes themes/night.tmTheme
```

Then use it with `theme = "tokyonight"` in the config file, or try it first with `--theme tokyonight`. Importing again replaces the file.

What happens:

1. chook starts Neovim headless (`nvim --headless -i NONE -n`) with **your normal Neovim config**, so every colour scheme you have installed is found, set up with the options you gave it. No files are opened and no ShaDa or swap files are written.
2. If the scheme is already the active one after your config ran, it is left as it is, so overrides your config makes after `colorscheme` are kept. Otherwise chook runs `:colorscheme NAME`.
3. Neovim writes every highlight group (`nvim_get_hl`) to a temporary file, which chook converts to a `.tmTheme` and checks by loading it back. Anything your plugins print on the way is ignored, unless something goes wrong; then the last lines are shown.

Neovim gets 30 seconds. If your config misbehaves when run like this (a plugin manager that starts installing things, prompts, errors), use the escape hatch:

```sh
chook --import-theme nvim:tokyonight --nvim-clean
```

`--nvim-clean` starts Neovim with `-u NONE` (no config, no plugins) and looks for `colors/NAME.lua` or `colors/NAME.vim` anywhere below your Neovim config and data directories (`~/.config/nvim`, `~/.local/share/nvim`: lazy.nvim, packer, vim-plug, paq and plain packages all keep plugins there). Each copy it finds is tried in turn until one loads. The scheme then uses its default options, not the ones from your config. Schemes that ship with Neovim (`habamax`, `retrobox`, ...) work in both modes.

Neovim 0.9 or newer is needed.

### How Neovim groups become theme colours

Each TextMate scope takes the first group in its list that has a colour (a Treesitter `@` group before the classic group). Links between groups are followed. A group without a colour is skipped rather than written as black; a group with only bold or italic (such as `@markup.strong`) is written as just that.

| Scope | Neovim groups |
|---|---|
| `comment` | `@comment`, `Comment` |
| `string` | `@string`, `String` |
| `constant.numeric` | `@number`, `Number` |
| `constant` | `@constant`, `Constant` |
| `constant.language` | `@boolean`, `@constant.builtin`, `Boolean`, `Constant` |
| `keyword`, `keyword.control`, `storage` | `@keyword`, `Keyword`, `Statement` |
| `storage.type.function`/`class`/`struct`/`enum`/`impl`/`trait` (`fn`, `def`, `class`) | `@keyword.function`, `@keyword`, `Keyword`, `Statement` |
| `storage.modifier` | `@keyword.modifier`, `@type.qualifier`, `StorageClass` |
| `keyword.operator` | `@operator`, `Operator` |
| `entity.name.function`, `support.function`, `variable.function`, `meta.function-call.generic` | `@function`, `Function` |
| `support.macro`, `entity.name.macro` | `@function.macro`, `Macro` |
| `variable` | `@variable`, `Identifier` |
| `variable.parameter` | `@variable.parameter`, `@parameter` |
| `entity.name.type`/`class`/`struct`/`enum`/`trait`, `support.type`, `support.class`, `storage.type` | `@type`, `Type` |
| `entity.name.namespace` | `@module`, `@namespace` |
| `meta.preprocessor` | `@keyword.directive`, `PreProc` |
| `constant.character.escape` | `@string.escape`, `SpecialChar`, `Special` |
| `string.regexp` | `@string.regexp`, `@string.regex`, `Special` |
| `entity.name.tag` | `@tag`, `Tag` |
| `entity.other.attribute-name` | `@tag.attribute`, `@attribute` |
| `markup.heading`, `entity.name.section` | `@markup.heading`, `@text.title`, `Title` |
| `markup.bold` | `@markup.strong`, `@text.strong` |
| `markup.italic` | `@markup.italic`, `@text.emphasis` |
| `markup.underline.link`, `string.other.link` | `@markup.link.url`, `@text.uri`, `Underlined` |
| `markup.raw` | `@markup.raw`, `@markup.raw.markdown_inline`, `@text.literal`, `String` |
| `markup.list` | `@markup.list`, `Special` |
| `markup.quote` | `@markup.quote`, `@text.quote` |
| `markup.inserted` | `DiffAdd`, `@diff.plus`, `Added`, `diffAdded` |
| `markup.deleted` | `DiffDelete`, `@diff.minus`, `Removed`, `diffRemoved` |
| `markup.changed` | `DiffChange`, `@diff.delta`, `Changed`, `diffChanged` |
| `invalid` | `@error`, `Error` |

The theme's text and background colour come from `Normal`, the selection from `Visual`, the caret from `Cursor` and the line highlight from `CursorLine` (chook itself only uses the text colour).

TextMate grammars mark `fn`, `def` and `class` as `storage.type`, which most `.tmTheme` files colour like types; the importer colours them as keywords instead, the way Neovim shows them.

## Using any .tmTheme

Themes for Sublime Text, TextMate and [bat](https://github.com/sharkdp/bat) use the same `.tmTheme` format. Copy one into the themes directory and refer to it by its file name without the extension, or give its path.

The colours for the rest of the interface are read from the same theme, so a theme you download colours headings and bullets as well as code:

| Interface element | Scope chook asks the theme for | If the theme has none |
|---|---|---|
| headings (always bold) | `markup.heading` | keyword colour, then the text colour |
| `inline code` | `markup.raw.inline`, then `markup.raw` | string colour |
| list bullets | `markup.list` | keyword colour |
| quote text (always italic) | `markup.quote` | comment colour |
| code fences, quote bars, reasoning, the footer | `comment` (colour only, not its italics) | the terminal's dim style |
| added lines in diffs | `markup.inserted` | the terminal's green |
| removed lines in diffs | `markup.deleted` | the terminal's red |

Code keeps the theme's bold, italic and underline. Rules written for a specific language (`markup.heading.markdown`) or a context (`text.html.markdown markup.raw`) are found too, because chook asks with the scope stacks syntect's Markdown, Rust and Diff grammars produce. If a theme has no default text colour, plain code is left in the terminal's own colour.

## Limitations

- Themes cannot change the background, so a light theme (such as `github`) is hard to read on a dark terminal and the other way round. Pick one that matches your terminal.
- A Neovim scheme that only sets terminal palette colours (`ctermfg`, no GUI colours) cannot be imported; chook says so. Schemes that pick colours from your terminal's palette at runtime are captured as they look with `termguicolors` on.
- Schemes with light and dark variants are imported in whatever variant your config selects (`background` is `dark` unless your config says otherwise). Set it in your config, or in a scheme's own setup, before importing.
- The import is a snapshot. Re-run it after changing your Neovim theme.
