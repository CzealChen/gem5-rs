{
  lib,
  stdenv,
  cmake,
  ninja,
  fetchFromGitHub,
}:

let
  rev = "7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da";
  yamlCppSrc = fetchFromGitHub {
    owner = "jbeder";
    repo = "yaml-cpp";
    rev = "yaml-cpp-0.9.0";
    hash = "sha256-+FOsPQY44h1g9tEw3O281LkiYKXdW2jnFKw+oTRkhGw=";
  };
  fmtSrc = fetchFromGitHub {
    owner = "fmtlib";
    repo = "fmt";
    rev = "10.2.1";
    hash = "sha256-pEltGLAHLZ3xypD/Ur4dWPWJ9BGVXwqQyKcDWVmC3co=";
  };
in
stdenv.mkDerivation {
  pname = "ramulator";
  version = "2.1-unstable-7bead6cb";

  src = fetchFromGitHub {
    owner = "CMU-SAFARI";
    repo = "ramulator2";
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
    printf '{"repository":"https://github.com/CMU-SAFARI/ramulator2","commit":"%s","yaml_cpp":"yaml-cpp-0.9.0","fmt":"10.2.1"}\n' "${rev}" > "$out/share/ramulator/identity.json"
    runHook postInstall
  '';

  meta = {
    description = "Ramulator 2.1 cycle-level DRAM simulator library";
    homepage = "https://github.com/CMU-SAFARI/ramulator2";
    license = lib.licenses.mit;
    platforms = lib.platforms.unix;
  };
}
