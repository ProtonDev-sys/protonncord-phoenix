# ProtonnCord themes

A theme is a folder in `%APPDATA%\ProtonnCord\themes` with a `theme.json` in it. It recolours Phoenix's design tokens and can draw an image behind the interface. The folder's name is the theme's ID; any name works.

```text
themes\midnight-orchid\theme.json
themes\midnight-orchid\sky.gif
```

Select a theme on **ProtonnCord → Themes**, or restore Discord's colours there. One theme is active at a time. The folder is watched: adding a theme, editing its `theme.json` or replacing its image applies within about half a second, with no restart. **Open folder** on the page opens the themes folder.

## theme.json

```json
{
  "name": "Midnight Orchid",
  "description": "Deep purple surfaces",
  "version": "1.0.0",
  "authors": ["Protonn"],
  "colors": { "background-base-lowest": "#0f0b1a", "text-default": "#ece6ff" },
  "background": { "image": "sky.gif", "fit": "cover", "opacity": 1.0, "dim": 0.3, "surfaces": 0.7, "panels": "#130f20" }
}
```

| Key | Value |
| --- | --- |
| `name` | Shown on the Themes page. Required. |
| `description` | Shown under the name. |
| `version`, `authors` | For readers of the file; not shown. |
| `colors` | Token names to colours. Optional. |
| `background` | An image behind the interface. Optional. |

A folder whose `theme.json` is not valid JSON or has no `name` is not listed. A theme with a colour that cannot be read, or a background that cannot be used, is listed with the reason.

## Colours

`colors` overrides any of Phoenix's design tokens. A colour is `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`. Tokens a theme does not name keep Discord's colour, so a theme can be two lines or all of them.

Phoenix has about 750 tokens, named as in Discord's design system: `background-base-lowest`, `background-surface-high`, `text-default`, `border-subtle`, `interactive-text-hover`, `status-danger` and so on. [themes/aurora/theme.json](../themes/aurora/theme.json) sets every one and is the list to copy from; [themes/midnight-orchid/theme.json](../themes/midnight-orchid/theme.json) is a short theme that sets only the main surfaces and text. [themes/christmas-cat](../themes/christmas-cat) is a whole theme: every colour, a photograph behind the interface, and `panels`. A token Phoenix does not have is ignored.

Colours apply over whichever of Discord's themes the account uses, including gradient client themes.

## Background

`background` draws an image from the theme's own folder behind Phoenix's interface: PNG, JPEG, WebP, BMP or an animated GIF, which plays.

| Key | Values | Default |
| --- | --- | --- |
| `image` | a file inside the theme's folder | required |
| `fit` | `cover`, `contain`, `stretch` or `tile` | `cover` |
| `opacity` | 0 to 1, how strongly the image shows | 1 |
| `dim` | 0 to 1, how much the image is darkened | 0 |
| `surfaces` | 0 to 1, how opaque Phoenix's sidebars, chat and panels stay over the image | 0.75 |
| `panels` | a colour for the panels of a gradient client theme | their own |

The host lowers the surfaces itself, so a theme with a background need not set any colours, and it lowers them evenly: with `surfaces` at 0.75 the title bar, server list, sidebar and chat each show a quarter of the image, however many layers Phoenix or a gradient client theme paints them in. Text, avatars, controls and cards over the panels stay solid.

A layer over the whole window, such as User Settings, stays solid: the text of what is under it would show through it otherwise.

An account with one of Discord's gradient client themes has its title bar, server list, sidebar and chat painted in that gradient's colours, which are not tokens, so `colors` does not reach them. `panels` paints those panels in one colour of the theme's instead, as see-through as `surfaces` says. It does nothing on an account with a standard theme, where the panels are already in the theme's token colours, and nothing where `surfaces` is 1. The account panel in the corner is too small to count as a panel and keeps the gradient's colour.

A background shows in the windows Phoenix fills with its base colour, such as the main window; a window Phoenix leaves see-through gets none.

## Sharing a theme

A theme is its folder: zip it, and whoever gets it unzips it into their themes folder. A theme is data only. It cannot run code, and its image must be a file in its own folder.
