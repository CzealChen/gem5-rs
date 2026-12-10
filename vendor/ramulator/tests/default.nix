{
  stdenv,
  cmake,
  ninja,
  pkg-config,
  ramulator,
}:

stdenv.mkDerivation {
  pname = "ramulator-consumer-test";
  version = "1";
  src = ./.;

  strictDeps = true;

  nativeBuildInputs = [
    cmake
    ninja
    pkg-config
  ];
  buildInputs = [ ramulator ];

  preConfigure = ''
    pkg-config --print-requires ramulator
    pkg-config --print-requires-private ramulator
  '';

  doCheck = stdenv.buildPlatform.canExecute stdenv.hostPlatform;

  installPhase = ''
    runHook preInstall
    touch "$out"
    runHook postInstall
  '';
}
