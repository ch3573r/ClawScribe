# Third-party software in ClawScribe

The [MIT license](LICENSE.md) covers ClawScribe and its upstream Meetily code.
See [NOTICE.md](NOTICE.md) for attribution. Third-party components retain their
own terms. The Windows installation folder includes this file, the two project
notices and a `licenses` directory.

## Audio tools

Windows releases include a separate [FFmpeg](https://ffmpeg.org/) executable
built from FFmpeg 8.0.1 and [LAME](https://lame.sourceforge.io/) 3.100.
FFmpeg is copyright the FFmpeg developers and distributed under the GNU Lesser
General Public License version 2.1 or later. LAME is copyright the LAME
developers and distributed under the GNU Library General Public License
version 2 or later. See `licenses/FFmpeg-LGPL-2.1.txt` and
`licenses/LAME-LGPL-2.0.txt`. ClawScribe invokes the executable separately.

To rebuild or modify the encoder, extract the installed
`licenses/encoder-source.tar` into an empty working directory. It contains
the complete unmodified source archives, checksums, build script and toolchain
inventory. In an MSYS2 UCRT64 shell with the listed build tools, run
`bash build-encoder.sh` from that directory. The script reuses the included
archives and writes `ffmpeg.exe` beside them. Keep these materials with the
executable when redistributing it.

Older Windows builds that used the Gyan essentials executable have different
terms. That executable is distributed under the GNU GPL version 3 or later.
The source archive described above applies only to the new encoder.

## Native libraries and interface

- whisper.cpp, llama.cpp and Silero VAD use MIT terms. sherpa-onnx uses Apache
  2.0. Their notices are under `licenses`.
- ONNX Runtime uses MIT terms. Microsoft DirectML and the Visual C++ runtime
  have separate Microsoft terms. See the DirectML and ONNX Runtime files in
  `licenses` and the redistribution information in [NOTICE.md](NOTICE.md).
- The bundled font families are covered by the accompanying SIL Open Font
  License files. Radix UI, Tiptap and dasp notices are also included.
- The installer includes `licenses/dependencies.txt` with Rust and JavaScript
  package versions, license identifiers, upstream links and supplied notices.
  This inventory includes build tools. For unmodified MPL 2.0 packages,
  including Symphonia, the versioned crates.io links provide the source.
  Use the Download link for the listed version.

## Optional services and downloads

Model weights and provider tools have their own terms. They are obtained
separately. The optional managed Codex CLI uses Apache 2.0. Its license and
notice are included for reference. Claude Code and Antigravity are downloaded
directly from their publishers only on request. No CLI is required for local
recording, transcription or built-in notes.
