# SPDX-License-Identifier: GPL-3.0-only

{
  runCommand,
  patchelf,
  intel-compute-runtime,
  level-zero-raytracing-support,
}:
runCommand "${intel-compute-runtime.name}-with-ray-tracing"
  {
    nativeBuildInputs = [ patchelf ];
    inherit (intel-compute-runtime) meta;
  }
  ''
    cp -r ${intel-compute-runtime} "$out"
    chmod -R u+w "$out"
    patchelf --add-rpath ${level-zero-raytracing-support}/lib "$out"/lib/libze_intel_gpu.so.1.*
  ''
