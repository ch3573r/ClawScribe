# Bundled fonts

These files come from the Google Fonts repository (`google/fonts`, folder
`ofl/<family>`) and are used unmodified. Each family is licensed under the SIL
Open Font License 1.1; its licence text is the `<Family>-OFL.txt` file here.

| Family | Files |
| --- | --- |
| Atkinson Hyperlegible | `AtkinsonHyperlegible-Regular.ttf`, `-Bold.ttf` |
| Fira Sans | `FiraSans-Regular.ttf`, `-Medium.ttf`, `-SemiBold.ttf`, `-Bold.ttf` |
| Geist | `Geist-Variable.ttf` |
| IBM Plex Mono | `IBMPlexMono-Regular.ttf`, `-Medium.ttf`, `-SemiBold.ttf` |
| IBM Plex Sans | `IBMPlexSans-Variable.ttf` |
| Inter | `Inter-Variable.ttf` |
| Lexend | `Lexend-Variable.ttf` |
| Source Sans 3 | `SourceSans3-Variable.ttf` |
| Source Serif 4 | `SourceSerif4-Variable.ttf` |

`src/lib/fonts.ts` loads them with `next/font/local`, so a build does not
contact a font service.
