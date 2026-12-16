# ProtonnCord themes

A theme is a folder in `%APPDATA%\ProtonnCord\themes` with a `theme.json` in it. It recolours Phoenix's design tokens, can base itself on one of Phoenix's own themes, set how saturated Phoenix's colours are, choose the fonts, round corners more or less, turn shadows off or recolour them, scale all text, and draw an image behind the interface. The folder's name is the theme's ID; any name works.

```text
themes\midnight-orchid\theme.json
themes\midnight-orchid\sky.gif
```

Select a theme on **ProtonnCord → Themes**, or restore Discord's colours there. One theme is active at a time. The folder is watched: adding a theme, editing its `theme.json` or replacing its image applies within about half a second, with no restart. **Open folder** on the page opens the themes folder.

## Making a theme in the app

**New theme** on the Themes page makes a theme from the colours Phoenix is showing, switches it on and opens its editor. **Edit** on any theme's card opens the same editor. Everything in it applies as it is changed and is saved to the theme's `theme.json`; there is nothing to save or reload.

| Tab | What it changes |
| --- | --- |
| **Colours** | The three colours the whole theme is made from (background, accent, text), and the parts most worth setting by themselves: the sidebar, the chat, the message box, text, links, buttons, borders, the status colours. |
| **Every colour** | Browse all colours or choose a category. Search is optional. Select **Show more colours** below the list to reveal more matches. **Changed in this theme** shows your explicit overrides. |
| **Shape and text** | Corners, shadows, text size, saturation and the three fonts, chosen from the fonts installed. |
| **Background** | An image behind the interface, how it fits, how strongly it shows, and how solid the panels over it stay. |

A colour's swatch opens Discord's colour picker under it: a square of the colour's shades, a strip of hues and a field for its hex. A colour that lets what is behind it show through has a slider for how much. The row's own field takes any colour written as in [Colours](#colours). **Reset** beside a value takes it out of the file, so it goes back to what the theme's main colours, or Phoenix, give it.

A theme's card also has **Duplicate** and **Remove**. Remove asks first and sends the folder to the Recycle Bin. **Import** on the Themes page brings in a theme from a `.zip` or a `theme.json`; **Export** in the editor writes the theme as a `.zip` in Downloads.

The themes that come with ProtonnCord can be edited and removed like any other. One that was removed is listed in `themes\.removed`, and an update does not bring it back; taking its line out of that file does.

## theme.json

```json
{
  "name": "Midnight Orchid",
  "description": "Deep purple surfaces",
  "version": "1.0.0",
  "authors": ["Protonn"],
  "base": "darker",
  "colors": { "background-base-lowest": "#0f0b1a", "text-default": "#ece6ff" },
  "saturation": 1,
  "panels": "#130f20",
  "fonts": { "text": "Segoe UI", "code": "Cascadia Code" },
  "radius": "6px",
  "shadows": "#07040fcc",
  "text-size": 1.1,
  "background": { "image": "sky.gif", "fit": "cover", "opacity": 1.0, "dim": 0.3, "surfaces": 0.7 }
}
```

| Key | Value | Default |
| --- | --- | --- |
| `name` | Shown on the Themes page. | required |
| `description` | Shown under the name. | the number of colours |
| `version`, `authors` | For readers of the file; not shown. | |
| `palette` | `background`, `accent` and, if wanted, `text`: three colours every token is made from. | none |
| `base` | `dark`, `darker`, `midnight` or `light`: the Phoenix theme the colours the theme does not set come from. | the one the account uses |
| `colors` | Token names to colours, over what `palette` or `base` gives. | none |
| `saturation` | 0 to 1, how saturated Phoenix's colours are: 0 is grey. | 1 |
| `panels` | One colour for the panels of a gradient client theme. | see below |
| `fonts` | The fonts for text, code and headings. | Phoenix's |
| `radius` | How round corners are: a scale from 0 (square) to 3, or the most any corner is rounded, from `"0px"` to `"64px"`. | Phoenix's |
| `shadows` | `false` or `"none"` for no shadows, or a colour to paint them in. | Phoenix's |
| `text-size` | 0.5 to 2: the size of all text, times Phoenix's own. | 1 |
| `background` | An image behind the interface. | none |

## Colours

`colors` overrides any of Phoenix's design tokens. A colour is `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, CSS's `rgb()`, `rgba()`, `hsl()` or `hsla()` (`rgb(88 101 242 / 50%)`, `hsl(235, 86%, 65%)`), or `transparent`. Tokens a theme does not name keep the colour of its `base`, or of the theme the account uses, so a theme can be two lines or all of them.

Phoenix has about 750 tokens, named as in Discord's design system: `background-base-lowest`, `background-surface-high`, `text-default`, `border-subtle`, `interactive-text-hover`, `status-danger` and so on. Hover, selected and pressed states are tokens too (`background-modifier-hover`, `interactive-background-selected`, ...). The three themes that come with ProtonnCord each set every one, so any of them is the list to copy from: [themes/aurora/theme.json](../themes/aurora/theme.json), [themes/midnight-orchid/theme.json](../themes/midnight-orchid/theme.json), which also sets `radius`, `shadows` and `text-size`, and [themes/christmas-cat](../themes/christmas-cat), which has a photograph behind the interface.

### A theme from three colours

```json
{ "name": "Dusk", "palette": { "background": "#141021", "accent": "#ff8800" } }
```

`palette` makes every one of Phoenix's tokens from a background and an accent: the six surfaces as steps of the background, borders and hover states tinted with it, text at four strengths that stay readable on each surface, and the controls, links and mentions from the accent. A light background makes a light theme. `text` sets the colour text is made from; without it text is near white or near black, tinted with the background. `colors` still overrides any token by name, so a theme can be three colours and two exceptions. The editor's **Colours** tab writes this key.

### A whole theme

Six tokens are the surfaces everything else sits on, from the lowest to the highest: `background-base-lowest` (the window itself, with its title bar and server list, and the sidebar), `background-base-lower` (the chat), `background-base-low` (the pages of User Settings), then `background-surface-high`, `-higher` and `-highest` (cards, menus, dialogs, pop-outs and what lies on them). `chat-background-default` is the message box and the profile panel beside a direct message; Discord gives it the colour of `background-surface-high`. A theme reads as one thing when those six are steps of one colour and the borders, hover and selected states, which Phoenix draws as see-through overlays (`border-subtle`, `interactive-background-hover`, `message-background-hover`, ...), are tinted the same way.

Text comes in four strengths (`text-strong`, `text-default`, `text-subtle`, `text-muted`), and the dimmest of them has to be readable on the highest surface, not only on the chat. The themes that come with ProtonnCord keep every one of those at 4.5:1 or better on each of the six surfaces.

The brand colour is in two kinds of token. Controls bring their own text and icon colours (`control-primary-background-*` with `control-primary-text-*`, `switch-background-selected-*` with `switch-thumb-background-selected-*`, `checkbox-*`, `radio-*`, `badge-primary-*`), so a bright accent can carry dark text there. `background-brand` and `interactive-accent-background-*` are painted under the interface's ordinary light text, so they need a shade that text is readable on. Aurora and Christmas Cat use a bright colour for the first kind and a deeper one for the second.

A token Phoenix does not have is ignored, and the theme's card says so ("2 colours Phoenix does not have"), so a misspelt name is easy to find.

The colours reach every window Phoenix draws: the main window, pop-outs, menus, tooltips, dialogs and User Settings, including the ProtonnCord pages, whose accents follow `background-brand`, `status-positive`, `status-warning` and `status-danger`.

`border-focus` colours the ring round whatever has keyboard focus. Phoenix draws that ring in one fixed blue, #00b0f4, whatever its own theme says, so the host repaints it as Phoenix uploads it: in `border-focus` where the theme or a plugin sets it, and at the theme's `saturation`.

A user's profile theme colours, nameplate and banner are theirs, not the interface's, and keep their colours, as images, avatars and role colours do.

### Light and dark

Without `base`, a theme's colours go over whichever of Phoenix's themes the account uses, so a short theme made for a dark theme looks different over the light one. With `base` set, every token the theme leaves out comes from that Phoenix theme instead, whatever the account uses. A theme that sets every colour needs no `base`.

### Gradient client themes

An account with one of Discord's gradient client themes has its window, server list, sidebar and chat painted in that gradient's colours, which are not tokens. While a theme colours any of the surfaces (`background-base-*`, `background-surface-*`, `bg-base-*`, `chat-background` and the like, from its own `colors` or from its `base`), those panels show the theme's surface colours in place of the gradient. `panels` paints them in one colour of the theme's instead. A theme that colours no surfaces and has no `panels` leaves the gradient as it is. The account panel in the corner follows the panels: it shows the theme's surface colour, or `panels`. So does the message box, which shows `chat-background-default`.

### Saturation

`saturation` lowers the saturation of every token colour and of a gradient client theme's panels, on top of the account's own Saturation setting in Accessibility. Like that setting, it does not change images, avatars, role colours or other content.

## Fonts

| Key | Replaces | Default |
| --- | --- | --- |
| `text` | `gg sans`, the font of almost all of Phoenix's text | `gg sans` |
| `code` | `gg sans mono`, in code blocks and inline code | `gg sans mono` |
| `headings` | `ABC Ginto Nord`, in large headings | `ABC Ginto Nord` |

A font is a family installed in Windows, named as the Fonts settings page shows it, such as `Segoe UI` or `Cascadia Code`. A family that is not installed is left out and Phoenix's own font is used, and the theme's card says so ("Inter is not installed"). Text that names another font, such as emoji, is not changed. Phoenix's bold and other weights use the family's nearest weight.

## Corners, shadows and text size

[themes/midnight-orchid/theme.json](../themes/midnight-orchid/theme.json) sets all three.

`radius` changes every rounded corner Phoenix draws: panels, cards, buttons, menus, pop-outs, dialogs, images and their shadows. A number scales each corner: `0` makes every corner square, `0.5` halves it, `2` doubles it. A size in pixels, such as `"4px"`, rounds no corner more than that, at 100% display scaling, and leaves smaller corners as they are. Shapes that are round all the way (avatars, status dots, pills) stay round, and no corner is rounded past half its shape.

`shadows` changes the shadows under menus, pop-outs, dialogs and cards. `false` or `"none"` removes them. A colour paints them in it, its alpha times each shadow's own, so `"#ff000080"` gives red shadows half as strong as Phoenix's. `true` leaves them as Phoenix draws them.

`text-size` scales all of Phoenix's text and the lines it sits in, on top of Phoenix's own zoom and chat font scaling in **Appearance**. Rows, buttons and bars whose height Phoenix fixes keep that height, so a large size can crowd them: 1.1 to 1.25 works well.

All three apply live, like everything else in the file, in every window.

## Background

`background` draws an image from the theme's own folder behind Phoenix's interface: PNG, JPEG, WebP, BMP or an animated GIF, which plays.

| Key | Values | Default |
| --- | --- | --- |
| `image` | a file inside the theme's folder | required |
| `fit` | `cover`, `contain`, `stretch` or `tile` | `cover` |
| `opacity` | 0 to 1, how strongly the image shows | 1 |
| `dim` | 0 to 1, how much the image is darkened | 0 |
| `surfaces` | 0 to 1, how opaque Phoenix's sidebars, chat and panels stay over the image | 0.75 |
| `panels` | as the top-level `panels`, which it is the older spelling of | |

The host lowers the surfaces itself, so a theme with a background need not set any colours, and it lowers them evenly: with `surfaces` at 0.75 the title bar, server list, sidebar and chat each show a quarter of the image, however many layers Phoenix or a gradient client theme paints them in. Text, avatars, controls and cards over the panels stay solid.

A layer over the whole window, such as User Settings, stays solid: the text of what is under it would show through it otherwise.

A background shows in the windows Phoenix fills with its base colour, such as the main window; a window Phoenix leaves see-through gets none.

Images are decoded off Phoenix's thread. Still images larger than 8192 pixels on a side are scaled down, and files over 64 MiB are not read. A GIF keeps up to 128 MiB of decoded frame pixels, not counting temporary decoding buffers. A GIF whose canvas alone exceeds that budget is not shown. An image that cannot be decoded is not shown: the theme applies without it, and its card says why.

## When a theme cannot be used

The Themes page lists every folder with a `theme.json`, and says on its card what is wrong with one that cannot be used: JSON that does not parse (with the line and column), no `name`, a colour that cannot be read, a value out of range, a `base` Phoenix does not have, or a background image that is missing or not an image. Such a theme cannot be switched on; fixing the file brings it back at once. A Vencord or BetterDiscord `.css` theme, a theme still in its `.zip`, or a `theme.json` dropped straight into the themes folder is listed with what to do instead.

## What a theme cannot change

Spacing. Phoenix sets each element's padding, gaps and height in its own code, in pixels, and lays them out as it draws: there is no one value for spacing to change. Scaling every length would also scale text, which `text-size` and Phoenix's zoom do already; scaling only padding and gaps would squeeze the content of rows whose height is fixed. Phoenix's own **Appearance** settings (zoom, chat font scaling, message spacing) still apply under any theme.

Corners and shadows a theme can only scale, cap or recolour; it cannot round a square corner or add a shadow Phoenix does not draw. `text-size` scales every font size alike; a theme cannot set one size for headings and another for messages.

Plugins can lay colours, saturation, `panels`, fonts, `radius`, `shadows` and `text-size` over the active theme with [`protoncord.theme`](plugin-api.md#protoncordtheme-v1-theme-since-19). What a plugin sets wins over the theme.

## Sharing a theme

A theme is its folder: **Export** in its editor zips it, and **Import** on the Themes page takes that `.zip`; unzipping it into the themes folder by hand does the same. A theme is data only. It cannot run code, and its image must be a file in its own folder.
