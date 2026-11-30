# design

The MixViu design-token system.

Documentation: <https://mixos.dev/design/> — source the component manual (not included in this source tree).

Use `content` for document areas (editor bodies, terminal grids and previews),
and `field` for controls and inputs. The resolved `content` pair currently
uses the effective field background and text foreground, with no colour
change. Scenes can name `design.content` and `design.content_text`;
`editor.background` remains a compatibility adapter for `content`.
