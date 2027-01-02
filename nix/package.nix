# SPDX-License-Identifier: AGPL-3.0-or-later
# The program with the web app and the OCR models in it – the same steps as the Dockerfile. Its tests run in CI, not here:
# they need PostgreSQL and the network of a machine.
{
  lib,
  rustPlatform,
  fetchPnpmDeps,
  pnpmConfigHook,
  pnpm_12,
  nodejs_26,
  perl,
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "aktujo";
  version = (lib.importTOML ../Cargo.toml).workspace.package.version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../LICENSE
      (lib.fileset.difference ../crates (lib.fileset.maybeMissing ../crates/aktujo-web/web))
      (lib.fileset.difference ../web (lib.fileset.maybeMissing ../web/node_modules))
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  # After a change of web/pnpm-lock.yaml: lib.fakeHash here, build, and take the hash Nix names.
  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version src;
    sourceRoot = "${finalAttrs.src.name}/web";
    pnpm = pnpm_12;
    fetcherVersion = 5;
    hash = "sha256-J8pAyehwglE97waqeNT7Fa0ySKwh94mr07HrpN5GqfY=";
  };
  pnpmRoot = "web";

  # Perl configures the OpenSSL that SQLCipher is built with.
  nativeBuildInputs = [
    nodejs_26
    perl
    pnpm_12
    pnpmConfigHook
  ];

  # The libraries Cargo.lock names, not a system's, which nixpkgs asks for.
  preBuild = ''
    unset AWS_LC_SYS_USE_SYSTEM LIBSQLITE3_SYS_USE_PKG_CONFIG OPENSSL_NO_VENDOR ZSTD_SYS_USE_PKG_CONFIG
    (cd web && node_modules/.bin/vite build)
  '';
  cargoBuildFlags = [
    "--package"
    "aktujo"
  ];
  doCheck = false;

  # What the image has in /usr/share/doc/aktujo.
  postInstall = ''
    install -Dm644 LICENSE crates/aktujo/licenses.txt -t $out/share/doc/aktujo
    install -Dm644 web/public/licenses.txt $out/share/doc/aktujo/web-app-licenses.txt
  '';

  meta = {
    description = "Your documents, kept safe – end to end";
    homepage = "https://aktujo.org";
    license = lib.licenses.agpl3Plus;
    mainProgram = "aktujo";
    platforms = lib.platforms.unix;
  };
})
