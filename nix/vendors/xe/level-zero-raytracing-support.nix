# SPDX-License-Identifier: GPL-3.0-only

{
  stdenv,
  lib,
  fetchFromGitHub,
  cmake,
  pkg-config,
  onetbb,
}:
stdenv.mkDerivation (finalAttrs: {
  pname = "level-zero-raytracing-support";
  version = "1.3.0";

  src = fetchFromGitHub {
    owner = "intel";
    repo = "level-zero-raytracing-support";
    tag = "v${finalAttrs.version}";
    hash = "sha256-s8fTYq7mzs13FWRQeeoSqxsCbSYpzhpK+MnZyXM2krs=";
  };

  nativeBuildInputs = [
    cmake
    pkg-config
  ];
  buildInputs = [ onetbb ];

  cmakeFlags = [
    (lib.cmakeFeature "CMAKE_BUILD_TYPE" "Release")
    (lib.cmakeFeature "ZE_RAYTRACING_TBB" "normal")
    # v1.3.0 declares CMake 3.1.0, and CMake 4.0 removed the compatibility with versions older than
    # 3.5: https://cmake.org/cmake/help/latest/release/4.0.html (checked on 2026-11-28).
    (lib.cmakeFeature "CMAKE_POLICY_VERSION_MINIMUM" "3.5")
  ];

  meta = {
    description = "Builder of ray tracing acceleration structures for Intel GPUs, loaded by the Level Zero driver";
    homepage = "https://github.com/intel/level-zero-raytracing-support";
    license = lib.licenses.asl20;
    platforms = [ "x86_64-linux" ];
  };
})
