{ lib
, stdenv
, cargo
, rustc
, pkg-config
, gettext
, desktop-file-utils
, wrapGAppsHook4
, makeWrapper
, gtk4
, libadwaita
, glib
, glib-networking
, libsoup_3
, libsecret
, zstd
, libseccomp
, wayland
, squashfsTools
, squashfuse
, dwarfs
, rustPlatform
, fetchCrate
, bubblewrap
, xdg-dbus-proxy
}:

let
  # Delta update client, installed as zsync-rs like the bundled build.
  # Keep the version in step with ZSYNC_RS_VERSION in the Makefile.
  zsync-rs = rustPlatform.buildRustPackage rec {
    pname = "zsync-rs";
    version = "0.3.0";
    src = fetchCrate {
      inherit pname version;
      hash = "sha256-LAU51dbMNl79reHkC6EyHfyZANyFVqgmceOzs54iB10=";
    };
    cargoHash = "sha256-HUba2g4UTzsDc62DoDVyrYWSN3kGyeo28nHFPR5C0Ic=";
    cargoBuildFlags = [ "--bin" "zsync" ];
    doCheck = false;
    postInstall = ''
      mv $out/bin/zsync $out/bin/zsync-rs
    '';
  };
in
stdenv.mkDerivation(finalAttrs: {
  pname = "app-manager";
  version = (lib.importTOML ./Cargo.toml).workspace.package.version;

  src = ./.;

  cargoDeps = rustPlatform.importCargoLock { lockFile = ./Cargo.lock; };

  nativeBuildInputs = [
    rustPlatform.cargoSetupHook
    cargo
    rustc
    pkg-config
    gettext
    desktop-file-utils
    wrapGAppsHook4
    makeWrapper
  ];

  buildInputs = [
    gtk4
    libadwaita
    glib
    glib-networking
    libsoup_3
    libsecret
    zstd
    wayland
    # Sandbox hardening: seccomp filter.
    libseccomp
  ];

  env.APP_MANAGER_SECCOMP = "enabled";

  makeFlags = [ "PREFIX=${placeholder "out"}" "BUNDLE=" ];

  dontWrapGApps = true;

  postFixup = let
    binPath = lib.makeBinPath [
      squashfsTools
      squashfuse
      dwarfs
      zsync-rs
      # Sandbox runtime dependencies, resolved from PATH at launch.
      bubblewrap
      xdg-dbus-proxy
    ];
  in ''
    wrapProgram $out/bin/app-manager \
      "''${gappsWrapperArgs[@]}" \
      --prefix PATH : "${binPath}:/run/wrappers/bin"
  '';

  meta = {
    description = "MacOS-style AppImage installer and manager for Linux";
    homepage = "https://github.com/kem-a/AppManager";
    license = lib.licenses.gpl3Plus;
    maintainers = [ ];
    platforms = lib.platforms.linux;
    mainProgram = "app-manager";
  };
})
