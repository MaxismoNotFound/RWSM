cmake_minimum_required(VERSION 3.25)
# All programs are Rust (src/Cargo.toml). C is only here because CMake then finds rc.exe, for the icon.
project(RWSM VERSION 0.1.0 LANGUAGES C)

# Compiled with rc.exe directly (the Ninja RC rule passes "-I dir", which this rc rejects).
set(RWSM_RC "${PROJECT_SOURCE_DIR}/src/rwsm-runtime/rwsm.rc")
set(RWSM_RES "${CMAKE_BINARY_DIR}/rwsm.res")
add_custom_command(OUTPUT "${RWSM_RES}"
    COMMAND "${CMAKE_RC_COMPILER}" /nologo /fo "${RWSM_RES}" "${RWSM_RC}"
    DEPENDS "${RWSM_RC}" "${PROJECT_SOURCE_DIR}/assets/brand/rwsm.ico"
    WORKING_DIRECTORY "${PROJECT_SOURCE_DIR}/src/rwsm-runtime")

find_program(CARGO cargo HINTS "$ENV{USERPROFILE}/.cargo/bin" REQUIRED)
# crt-static: the Visual C++ runtime goes inside the programs, so a PC doesn't need it installed.
# The paths are remapped so the programs don't carry the builder's user name. They go in --config, not
# RUSTFLAGS, which splits at spaces (and would override --config, hence unset).
set(RWSM_CARGO_HOME "$ENV{CARGO_HOME}")
if(NOT RWSM_CARGO_HOME)
    set(RWSM_CARGO_HOME "$ENV{USERPROFILE}/.cargo")
endif()
file(TO_NATIVE_PATH "${RWSM_CARGO_HOME}" RWSM_CARGO_HOME)
file(TO_NATIVE_PATH "${PROJECT_SOURCE_DIR}" RWSM_SOURCE)
set(RWSM_CARGO "${CMAKE_COMMAND}" -E env --unset=RUSTFLAGS --unset=CARGO_ENCODED_RUSTFLAGS "RWSM_RES=${RWSM_RES}" "${CARGO}")
set(RWSM_CARGO_ARGS --release --locked --manifest-path "${PROJECT_SOURCE_DIR}/src/Cargo.toml" --target-dir "${CMAKE_BINARY_DIR}/cargo"
    --config "build.rustflags=['-Ctarget-feature=+crt-static','--remap-path-prefix=${RWSM_CARGO_HOME}=cargo','--remap-path-prefix=${RWSM_SOURCE}=rwsm']")
set(RWSM_BUILT "${CMAKE_BINARY_DIR}/cargo/release")
set(RWSM_BIN "${CMAKE_BINARY_DIR}/bin/Release")
add_custom_target(rwsm_rust ALL
    COMMAND ${RWSM_CARGO} build ${RWSM_CARGO_ARGS}
    COMMAND "${CMAKE_COMMAND}" -E make_directory "${RWSM_BIN}"
    COMMAND "${CMAKE_COMMAND}" -E copy_if_different "${RWSM_BUILT}/rwsm.exe" "${RWSM_BUILT}/rwsmd.exe" "${RWSM_BUILT}/rwsmlaunch.exe" "${RWSM_BUILT}/rwsm-vm.exe" "${RWSM_BUILT}/RwsmManager.exe" "${RWSM_BIN}"
    COMMAND "${CMAKE_COMMAND}" "-DFROM=${RWSM_BUILT}" "-DTO=${RWSM_BIN}" -P "${PROJECT_SOURCE_DIR}/src/rwsm-manager/copy-winui.cmake"
    DEPENDS "${RWSM_RES}" USES_TERMINAL VERBATIM)

enable_testing()
add_test(NAME rwsm_rust_tests COMMAND ${RWSM_CARGO} test ${RWSM_CARGO_ARGS})
find_program(RWSM_TEST_BASH NAMES bash PATHS "${PROJECT_SOURCE_DIR}/toolchains/msys64/usr/bin" NO_DEFAULT_PATH)
if(RWSM_TEST_BASH)
    add_test(NAME rwsm_stage_installer_tests COMMAND "${RWSM_TEST_BASH}"
        "${PROJECT_SOURCE_DIR}/tests/rwsm-stage-installer-tests.sh"
        "${PROJECT_SOURCE_DIR}/src/rwsm-guest/provision/rwsm-stage-installer.sh")
endif()
