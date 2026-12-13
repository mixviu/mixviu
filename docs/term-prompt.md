# Term prompt colour

Term identifies itself to child shells as `TERM_PROGRAM=MixViu-Term`.
Mix's built-in prompt uses the terminal's default foreground there, and keeps
its green/blue fallback in other terminals. The supplied `markc/rc`
`60-prompt.mix` also uses plain text in Term; its `LABEL` remains unchanged.

Both Mix editors paint prompt boundaries with OSC 133 A/B. Rio stores prompt
provenance with each cell, so scrolling and reflow retain it. SGR resets clear
styling without ending the prompt zone. Term resolves default-foreground
prompt cells through `design::roles::term_prompt` (`term.prompt`): the selected
accent hue/chroma with lightness solved against the text surface, targeting
5.5:1 on quantised sRGB output with a required 4.5:1 floor. Mono stays neutral.
The result is cached by accent/surface and invalidates idle rows when changed.

Explicit ANSI foregrounds and OSC colour overrides keep their normal meaning.
A user `prompt()` returning `"\e[31mred prompt\e[0m "` therefore stays red.
Uncoloured command input after OSC 133 B uses ordinary text ink.

An existing rc that emits ANSI colours remains explicitly coloured. To opt its
default prompt into the scheme, return plain text when `TERM_PROGRAM` equals
`MixViu-Term`; retain its usual ANSI output elsewhere.
