{
  lib,
  stdenv,
  fetchFromGitHub,
  callPackage,
  cmake,
  ninja,
  pkg-config,
  fmt,
  yaml-cpp,
}:

let
  identity = builtins.fromJSON (builtins.readFile ../../configs/ramulator/identity.json);
  repository = lib.splitString "/" (lib.removePrefix "https://github.com/" identity.repository);
in
assert fmt.version == identity.fmt;
assert yaml-cpp.version == identity.yaml-cpp;
stdenv.mkDerivation (finalAttrs: {
  pname = "ramulator";
  version = "2.1-unstable-2026-11-04";

  src = fetchFromGitHub {
    owner = builtins.elemAt repository 0;
    repo = builtins.elemAt repository 1;
    rev = identity.commit;
    hash = "sha256-eeat3RxavmE62RQicklpNATTOhCFV6NaxXpl4Dwa1fE=";
  };

  patches = [
    ./factory-initialization.patch
    ./cmake-packaging.patch
  ];

  outputs = [
    "out"
    "dev"
  ];

  strictDeps = true;

  nativeBuildInputs = [
    cmake
    ninja
  ];

  propagatedBuildInputs = [
    fmt
    yaml-cpp
  ];

  cmakeFlags = [
    (lib.cmakeBool "RAMULATOR_PYTHON_BINDINGS" false)
    (lib.cmakeBool "CMAKE_CXX_SCAN_FOR_MODULES" false)
    (lib.cmakeFeature "RAMULATOR_SOURCE_REVISION" finalAttrs.src.rev)
  ];

  doInstallCheck = stdenv.buildPlatform.canExecute stdenv.hostPlatform;
  nativeInstallCheckInputs = [ pkg-config ];

  installCheckPhase = ''
    runHook preInstallCheck
    export PKG_CONFIG_PATH="$dev/lib/pkgconfig:$PKG_CONFIG_PATH"
    test "$(pkg-config --variable=source_revision ramulator)" = "${finalAttrs.src.rev}"
    cmake -S ${./tests} -B install-check \
      -DCMAKE_PREFIX_PATH="$dev" -DCMAKE_BUILD_TYPE=Release
    cmake --build install-check
    ctest --test-dir install-check --output-on-failure
    runHook postInstallCheck
  '';

  passthru.tests.consumer = callPackage ./tests {
    ramulator = finalAttrs.finalPackage;
  };

  meta = {
    description = "Cycle-level DRAM simulator library";
    homepage = identity.repository;
    license = lib.licenses.mit;
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
})
