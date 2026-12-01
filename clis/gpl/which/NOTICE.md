# which: licence notice

GNU which is licensed under the GNU General Public License, version 3 or
(at your option) any later version (GPL-3.0-or-later); see `COPYING` in its
source, which `which.toml` pins.

Everything in this directory is distributed under the same licence,
GPL-3.0-or-later: `which.toml` and `patches/` (including `which-wasi.patch`,
our modification to which). It is not covered by eryx's MIT/Apache-2.0
licence.

- **Source:** the which release `which.toml` pins (the release tarball and its
  sha256), plus the patch here, are the complete corresponding source of the
  component `mise run build-cli -- clis/gpl/which/which.toml` builds. It
  statically links nothing but the WASI SDK's libc, whose notices are the C
  lane's (`third_party/manual.toml`).
- **Separation:** the which component is its own artifact. It is not linked
  into, embedded in or shipped with the eryx crates or binaries; a sandbox
  loads it at run time, as any command.
- **Open questions:** whether and how eryx ships GPL components at all
  (artifacts, notices, an SBOM) is tracked in eryx-org/eryx#837, and needs a
  licensing review before any release includes one.
