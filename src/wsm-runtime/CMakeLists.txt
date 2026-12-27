add_library(wsm-appman STATIC
    src/app_registry.cpp
    src/guest_bridge.cpp
    src/shell_integration.cpp
    src/provisioner.cpp
    src/runtime_host.cpp
    src/window_streamer.cpp
    src/setup_assistant.cpp
    src/runtime_storage.cpp
    src/app_installer.cpp
    src/webdav_server.cpp
    src/updater.cpp
    src/macos27_build.cpp
    src/runtime_password.cpp
)
target_include_directories(wsm-appman PUBLIC
    "${CMAKE_CURRENT_SOURCE_DIR}/include"
)
target_link_libraries(wsm-appman PUBLIC
    wsm-core
    wsm-compositor
    wsm-services
    ws2_32
    ole32
    shell32
    advapi32
    psapi
    winhttp
    bcrypt
)

add_executable(wsm src/wsm_cli.cpp)
target_link_libraries(wsm PRIVATE
    wsm-core
    wsm-compositor
    wsm-services
    wsm-appman
)

add_executable(wsmd src/wsmd.cpp)
target_link_libraries(wsmd PRIVATE
    wsm-core
    wsm-compositor
    wsm-services
    wsm-appman
    ws2_32
    dbghelp
)

# Target of every Mac app's Start menu / Desktop shortcut (GUI subsystem: no console flash).
add_executable(wsmlaunch WIN32 src/wsm_app_launcher.cpp)
target_include_directories(wsmlaunch PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/include")
target_link_libraries(wsmlaunch PRIVATE ws2_32 shell32)

# App icon: compiled with rc.exe directly (the Ninja RC rule passes "-I dir", which this rc rejects).
set(WSM_RES "${CMAKE_CURRENT_BINARY_DIR}/wsm.res")
add_custom_command(OUTPUT "${WSM_RES}"
    COMMAND "${CMAKE_RC_COMPILER}" /nologo /fo "${WSM_RES}" "${CMAKE_CURRENT_SOURCE_DIR}/wsm.rc"
    DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/wsm.rc" "${CMAKE_SOURCE_DIR}/assets/brand/wsm.ico"
    WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}")
add_custom_target(wsm_icon_res DEPENDS "${WSM_RES}")
foreach(t wsm wsmd wsmlaunch)
    add_dependencies(${t} wsm_icon_res)
    target_link_options(${t} PRIVATE "${WSM_RES}")
endforeach()

# WSM's window is a Rust program (src/wsm-manager). It shares the password, port and folder code with
# wsmd through this small C++ library, built with the release C runtime in every configuration: Rust's.
add_library(wsm-manager-bridge STATIC src/manager_bridge.cpp src/runtime_password.cpp ../wsm-core/src/event_log.cpp)
target_include_directories(wsm-manager-bridge PRIVATE include ../wsm-core/include)
set_target_properties(wsm-manager-bridge PROPERTIES MSVC_RUNTIME_LIBRARY MultiThreadedDLL)

find_program(CARGO cargo HINTS "$ENV{USERPROFILE}/.cargo/bin" REQUIRED)
set(WSM_CARGO "${CMAKE_COMMAND}" -E env "WSM_BRIDGE_LIB=$<TARGET_FILE:wsm-manager-bridge>" "WSM_RES=${WSM_RES}" "${CARGO}")
set(WSM_CARGO_ARGS --release --locked --manifest-path "${PROJECT_SOURCE_DIR}/src/wsm-manager/Cargo.toml" --target-dir "${CMAKE_BINARY_DIR}/cargo")
add_custom_target(WsmManager ALL
    COMMAND ${WSM_CARGO} build ${WSM_CARGO_ARGS}
    COMMAND "${CMAKE_COMMAND}" -E copy_if_different "${CMAKE_BINARY_DIR}/cargo/release/WsmManager.exe" "$<TARGET_FILE_DIR:wsmd>/WsmManager.exe"
    USES_TERMINAL VERBATIM)
add_dependencies(WsmManager wsm-manager-bridge wsm_icon_res wsmd)
set(WSM_MANAGER_TEST ${WSM_CARGO} test ${WSM_CARGO_ARGS} PARENT_SCOPE)
