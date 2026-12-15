{
  lib,
  llama-cpp,
  fetchFromGitHub,
  fetchurl,
  runCommand,
  nodejs_latest,
  npmHooks,
  mesa,
  makeWrapper,
  symlinkJoin,
}:

let
  # The Vulkan backend builds its own Shaderc. Pin the revisions from the
  # source's ggml/src/ggml-vulkan/cmake/shaderc/sources.json so the sandbox
  # never downloads them during configure.
  shadercArchive =
    name: rev: sha256:
    fetchurl {
      url = "https://codeload.github.com/${name}/tar.gz/${rev}";
      inherit sha256;
    };
  shadercSources = runCommand "ggml-vulkan-shaderc-sources" { } ''
    unpack() {
      mkdir -p "$2"
      tar -xzf "$1" --strip-components=1 -C "$2"
    }
    unpack ${shadercArchive "google/shaderc" "b64fd42c4a2a9d501c47aca5d3571f7673a5e9cc" "b0f73c2f50df5f24e78fae6d04f1e95131c65ea3ea13fd8998a317a5d632a51f"} "$out"
    unpack ${shadercArchive "KhronosGroup/glslang" "e1b562a8bed273a02f30b59b66a5d499793cede5" "907174a24713c6202c146f164bf81783f1fbc79c8cb821a30f18f159eb980312"} "$out/third_party/glslang"
    unpack ${shadercArchive "KhronosGroup/SPIRV-Tools" "ef96ed763b43b59b33b31b362f09a02b729fa1c9" "82c62146083fd558735a3171cf97cfc47903ca7d368482e87f94bd44883c0f00"} "$out/third_party/spirv-tools"
    unpack ${shadercArchive "KhronosGroup/SPIRV-Headers" "04fd3caa1e8267e4d95c806cad901181728e1006" "392f4801409aad9c4f1b77745f179952fd6264e4c8bd0fc1bc45dfa6807bf6d0"} "$out/third_party/spirv-headers"
  '';

  engine = (llama-cpp.override { vulkanSupport = true; }).overrideAttrs (
    final: previous: {
      version = "b13304";
      src = fetchFromGitHub {
        owner = "ggml-org";
        repo = "llama.cpp";
        rev = "2dbf557c41a1969a54e1118c9db61c1617ad84b1";
        hash = "sha256-NVCsKQJSiOmiVCId1alvcTSFD3Zd7K30Ohj0AMptsdo=";
      };
      # OpenCode uses the API; omit UI assets and their npm build entirely.
      nativeBuildInputs = lib.subtractLists [
        nodejs_latest
        npmHooks.npmConfigHook
      ] previous.nativeBuildInputs;
      npmDeps = null;
      preConfigure = "";
      cmakeFlags =
        lib.filter (
          flag: !(lib.hasPrefix "-DLLAMA_BUILD_NUMBER" flag || lib.hasPrefix "-DLLAMA_BUILD_COMMIT" flag)
        ) previous.cmakeFlags
        ++ [
          (lib.cmakeBool "LLAMA_BUILD_UI" false)
          (lib.cmakeBool "LLAMA_USE_PREBUILT_UI" false)
          (lib.cmakeFeature "LLAMA_BUILD_NUMBER" "0")
          (lib.cmakeFeature "LLAMA_BUILD_COMMIT" final.src.rev)
          (lib.cmakeFeature "GGML_VULKAN_SHADERC_SOURCE_DIR" "${shadercSources}")
        ];
      meta = previous.meta // {
        description = "llama.cpp with Vulkan and a matching Radeon driver";
        homepage = "https://github.com/ggml-org/llama.cpp";
        mainProgram = "llama-server";
        platforms = lib.platforms.linux;
      };
    }
  );
in
symlinkJoin {
  name = "llama-vulkan-${engine.version}";
  inherit (engine) version meta;
  paths = [ engine ];
  nativeBuildInputs = [ makeWrapper ];
  # A Nix executable cannot resolve Arch's relative Radeon ICD library path.
  # Bundle the matching driver so the same runtime works on Arch and NixOS.
  postBuild = ''
    for program in llama-server llama-bench; do
      wrapProgram "$out/bin/$program" --set VK_DRIVER_FILES \
        "${mesa}/share/vulkan/icd.d/radeon_icd.x86_64.json"
    done
  '';
}
