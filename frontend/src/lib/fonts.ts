import localFont from 'next/font/local'

// The font files are part of the repository (src/fonts, SIL Open Font License),
// so a build needs no network. Variable files cover their whole weight range.
// Nothing is preloaded: only the family the user picked is read from disk.
const sourceSans3 = localFont({
  src: '../fonts/SourceSans3-Variable.ttf',
  weight: '200 900',
  variable: '--font-source-sans-3',
  preload: false,
})

const atkinson = localFont({
  src: [
    { path: '../fonts/AtkinsonHyperlegible-Regular.ttf', weight: '400' },
    { path: '../fonts/AtkinsonHyperlegible-Bold.ttf', weight: '700' },
  ],
  variable: '--font-atkinson',
  preload: false,
})

const lexend = localFont({
  src: '../fonts/Lexend-Variable.ttf',
  weight: '100 900',
  variable: '--font-lexend',
  preload: false,
})

const firaSans = localFont({
  src: [
    { path: '../fonts/FiraSans-Regular.ttf', weight: '400' },
    { path: '../fonts/FiraSans-Medium.ttf', weight: '500' },
    { path: '../fonts/FiraSans-SemiBold.ttf', weight: '600' },
    { path: '../fonts/FiraSans-Bold.ttf', weight: '700' },
  ],
  variable: '--font-fira-sans',
  preload: false,
})

const ibmPlexSans = localFont({
  src: '../fonts/IBMPlexSans-Variable.ttf',
  weight: '100 700',
  variable: '--font-ibm-plex-sans',
  preload: false,
})

const inter = localFont({
  src: '../fonts/Inter-Variable.ttf',
  weight: '100 900',
  variable: '--font-inter',
  preload: false,
})

const geist = localFont({
  src: '../fonts/Geist-Variable.ttf',
  weight: '100 900',
  variable: '--font-geist',
  preload: false,
})

const sourceSerif4 = localFont({
  src: '../fonts/SourceSerif4-Variable.ttf',
  weight: '200 900',
  variable: '--font-source-serif-4',
  preload: false,
})

// Utility/data face: timestamps, durations, speaker labels, model ids, paths,
// shortcuts. Transcription is data, so its values read as data.
const plexMono = localFont({
  src: [
    { path: '../fonts/IBMPlexMono-Regular.ttf', weight: '400' },
    { path: '../fonts/IBMPlexMono-Medium.ttf', weight: '500' },
    { path: '../fonts/IBMPlexMono-SemiBold.ttf', weight: '600' },
  ],
  variable: '--font-plex-mono',
  preload: false,
})

// On <html>, so the font tokens set on the root element can resolve them.
export const fontVariables = [sourceSans3, atkinson, lexend, firaSans, ibmPlexSans, inter, geist, sourceSerif4, plexMono]
  .map((font) => font.variable)
  .join(' ')
