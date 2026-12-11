{
  lib,
  stdenv,
  cmake,
  ninja,
  fetchFromGitHub,
}:

let
  identityFile = ../configs/ramulator/identity.json;
  identity = builtins.fromJSON (builtins.readFile identityFile);
  repository = lib.splitString "/" (lib.removePrefix "https://github.com/" identity.repository);
  rev = identity.commit;
  yamlCppSrc = fetchFromGitHub {
    owner = "jbeder";
    repo = "yaml-cpp";
    rev = identity.yaml_cpp;
    hash = "sha256-+FOsPQY44h1g9tEw3O281LkiYKXdW2jnFKw+oTRkhGw=";
  };
  fmtSrc = fetchFromGitHub {
    owner = "fmtlib";
    repo = "fmt";
    rev = identity.fmt;
    hash = "sha256-pEltGLAHLZ3xypD/Ur4dWPWJ9BGVXwqQyKcDWVmC3co=";
  };
in
stdenv.mkDerivation {
  pname = "ramulator";
  version = "2.1-unstable-${builtins.substring 0 8 rev}";

  src = fetchFromGitHub {
    owner = builtins.elemAt repository 0;
    repo = builtins.elemAt repository 1;
    inherit rev;
    hash = "sha256-eeat3RxavmE62RQicklpNATTOhCFV6NaxXpl4Dwa1fE=";
  };

  nativeBuildInputs = [
    cmake
    ninja
  ];

  cmakeFlags = [
    "-GNinja"
    "-DCMAKE_BUILD_TYPE=Release"
    "-DRAMULATOR_PYTHON_BINDINGS=OFF"
    "-DFETCHCONTENT_FULLY_DISCONNECTED=ON"
    "-DFETCHCONTENT_SOURCE_DIR_YAML-CPP=${yamlCppSrc}"
    "-DFETCHCONTENT_SOURCE_DIR_FMT=${fmtSrc}"
  ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/lib" "$out/include" "$out/share/ramulator/python"
    cp -a ../libramulator${stdenv.hostPlatform.extensions.sharedLibrary}* "$out/lib/"
    (cd ../src && find ramulator -name '*.h' -exec install -Dm644 {} "$out/include/{}" \;)
    cp -r ../python/ramulator "$out/share/ramulator/python/ramulator"
    install -m644 ${identityFile} "$out/share/ramulator/identity.json"
    runHook postInstall
  '';

  meta = {
    description = "Ramulator 2.1 cycle-level DRAM simulator library";
    homepage = identity.repository;
    license = lib.licenses.mit;
    platforms = lib.platforms.unix;
  };
}
