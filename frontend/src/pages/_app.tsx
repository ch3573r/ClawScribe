import type { AppProps } from 'next/app';
import { useLayoutEffect } from 'react';
import '@/app/globals.css';
import { fontVariables } from '@/lib/fonts';

// Pages Router windows have their own entry point, outside the desktop shell.
export default function WindowApp({ Component, pageProps }: AppProps) {
  // Keep the font CSS in the Pages Router bundle. _document sets the same
  // classes in the exported HTML so the first paint has the bundled font.
  useLayoutEffect(() => {
    document.documentElement.classList.add(...fontVariables.split(' '));
  }, []);

  return <Component {...pageProps} />;
}
