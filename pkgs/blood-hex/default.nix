# Hex 4 beta, the rewrite in Blood. Upstream's Linux archive links a CPU-only
# transcribe.cpp (https://github.com/anomalyco/hex/issues/4693): on the laptop, 26 s
# for a 41 s clip instead of 1.6 s. Build from source with Vulkan until it ships one.
{
  lib,
  applyPatches,
  llvmPackages,
  autoPatchelfHook,
  cmake,
  curl,
  fetchFromGitHub,
  fetchurl,
  fetchzip,
  ffmpeg,
  fontconfig,
  freetype,
  harfbuzz,
  libGL,
  libx11,
  libxcb,
  libxext,
  libxi,
  libxkbcommon,
  libxrandr,
  libxtst,
  makeWrapper,
  mesa,
  ninja,
  pipewire,
  playerctl,
  pulseaudio,
  alsa-lib,
  dbus,
  shaderc,
  spirv-headers,
  vulkan-headers,
  vulkan-loader,
  wayland,
  wireplumber,
  wl-clipboard,
  wtype,
}:
let
  inherit (llvmPackages) stdenv;
  # `host-tools update-blood-hex` writes these together: the app's release and the
  # toolchain that its scripts/install-toolchain.sh names.
  pins = lib.importJSON ./pins.json;
  inherit (pins) bloodVersion bloodRev transcribeRev wgpuVersion;

  upstream = fetchFromGitHub {
    owner = "anomalyco";
    repo = "hex";
    inherit (pins) rev;
    hash = pins.hashes.src;
  };
  src = applyPatches {
    src = upstream;
    patches = [ ./hex-microphone.patch ];
  };

  compiler = fetchurl {
    url = "https://github.com/anomalyco/blood/releases/download/v${bloodVersion}/blood-${bloodVersion}-linux-x86_64.tar.gz";
    sha256 = pins.compilerSha256;
  };
  bloodPackages = fetchFromGitHub {
    owner = "anomalyco";
    repo = "blood";
    rev = bloodRev;
    sparseCheckout = [ "pkg" ];
    hash = pins.hashes.bloodPackages;
  };
  transcribe = fetchFromGitHub {
    owner = "anomalyco";
    repo = "transcribe.cpp";
    rev = transcribeRev;
    fetchSubmodules = true;
    hash = pins.hashes.transcribe;
  };
  wgpu = fetchzip {
    url = "https://github.com/gfx-rs/wgpu-native/releases/download/${wgpuVersion}/wgpu-linux-x86_64-release.zip";
    stripRoot = false;
    hash = pins.hashes.wgpu;
  };
  # Opened with dlopen, so autoPatchelf cannot see them.
  runtimeLibraries = [ alsa-lib dbus libGL libx11 libxext libxi libxrandr libxtst pulseaudio vulkan-loader wayland ];
  runtimeTools = [ curl ffmpeg pipewire playerctl pulseaudio wireplumber wl-clipboard wtype ];
in
stdenv.mkDerivation {
  pname = "blood-hex";
  inherit (pins) version;
  inherit src;
  # The updater builds each one to learn its hash.
  passthru.sources = { src = upstream; inherit bloodPackages transcribe wgpu; };

  nativeBuildInputs = [ autoPatchelfHook cmake makeWrapper ninja shaderc ];
  buildInputs = [
    fontconfig
    freetype
    harfbuzz
    libx11
    libxcb
    libxext
    libxi
    libxkbcommon
    libxrandr
    libxtst
    spirv-headers
    stdenv.cc.cc.lib
    vulkan-headers
    vulkan-loader
    wayland
  ];
  dontUseCmakeConfigure = true;
  dontUseNinjaBuild = true;
  dontUseNinjaInstall = true;

  postPatch = ''
    patchShebangs scripts
    # Left to find a compiler itself, Blood links hex_dsp without Nix's libc.
    substituteInPlace scripts/build.sh \
      --replace-fail 'unset BLOOD_CC' 'export BLOOD_CC="$ROOT/shim/dsp-cc"'

    live=.toolchain/live-${builtins.substring 0 9 bloodRev}
    mkdir -p "$live/bin" "$live/pkg"
    tar -xzf ${compiler} -C "$live/bin"
    patchelf --set-interpreter "$(cat ${stdenv.cc}/nix-support/dynamic-linker)" "$live/bin/blood"
    cp -r ${bloodPackages}/pkg/{abi,objc,ui,bsqlite,verify,color,gpu,motion,image} "$live/pkg/"
    cp -r ${wgpu} .toolchain/wgpu-native-${wgpuVersion}
    chmod -R u+w .toolchain
  '';

  buildPhase = ''
    runHook preBuild
    export HOME=$TMPDIR

    # Blood clears the environment for native packages, and the Nix compiler wrapper
    # finds headers and libraries through it. Put it back at each call.
    mkdir -p shim
    {
      echo '#!${stdenv.shell}'
      export -p | grep -E '^declare -x NIX_'
      echo 'export NIX_CFLAGS_COMPILE+=" -I${lib.getDev freetype}/include/freetype2 -I${lib.getDev harfbuzz}/include/harfbuzz"'
      echo 'exec ${stdenv.cc}/bin/clang "$@"'
    } > shim/clang
    printf '#!%s\nexec %s "$@"\n' '${stdenv.shell}' "$PWD/shim/clang" > shim/dsp-cc
    chmod +x shim/clang shim/dsp-cc
    export PATH=$PWD/shim:$PATH

    bash scripts/bootstrap.sh
    bash scripts/build-transcribe.sh linux-x86_64 --src ${transcribe} --vulkan --install --jobs "$NIX_BUILD_CORES"
    bash scripts/build.sh --release --fast --version "$version"
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    install -Dm755 .build/blood-hex -t "$out/bin"
    install -Dm755 .build/libhex_dsp.so .build/libwgpu_native.so -t "$out/lib"
    mkdir -p "$out/share"
    cp -r .build/resources "$out/share/blood-hex"
    install -Dm644 resources/icons/ruby.png "$out/share/icons/hicolor/512x512/apps/blood-hex.png"
    runHook postInstall
  '';

  runtimeDependencies = runtimeLibraries;
  # Arch's Vulkan drivers need host libraries that a Nix executable cannot load.
  postFixup = ''
    # Without the channel, every Linux install counts as a development build and
    # keeps its data in ~/.blood-hex-dev.
    wrapProgram "$out/bin/blood-hex" \
      --set-default BLOOD_HEX_CHANNEL release \
      --prefix PATH : ${lib.makeBinPath runtimeTools} \
      --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath runtimeLibraries} \
      --set-default VK_DRIVER_FILES ${mesa}/share/vulkan/icd.d
  '';

  # Fails if the build silently fell back to CPU speech recognition.
  doInstallCheck = true;
  installCheckPhase = ''
    grep -q ggml_vulkan "$out/bin/.blood-hex-wrapped"
  '';

  meta = {
    description = "Local voice dictation, Hex 4 beta written in Blood";
    homepage = "https://anoma.ly/hex/blood/";
    license = lib.licenses.mit;
    mainProgram = "blood-hex";
    platforms = [ "x86_64-linux" ];
  };
}
