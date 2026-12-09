# The Android JNI library: the adapter in markdown_core_kotlin_jni.c over the
# parser's C ABI, linked with the static library the Rust crate builds for
# the ABI's Rust target (packages/markdown-core-rs). Only the static library
# is built, so cargo needs the target's standard library and no linker.
cmake_minimum_required(VERSION 3.22.1)
project(markdown_core_kotlin_android LANGUAGES C)

set(MARKDOWN_CORE_ROOT
    "${CMAKE_CURRENT_LIST_DIR}/../../../../../.."
    CACHE PATH "Path to the markdown-core repository root")
get_filename_component(MARKDOWN_CORE_ROOT "${MARKDOWN_CORE_ROOT}" ABSOLUTE)
set(MARKDOWN_CORE_CRATE "${MARKDOWN_CORE_ROOT}/packages/markdown-core-rs")

if(ANDROID_ABI STREQUAL "arm64-v8a")
    set(MARKDOWN_CORE_TRIPLE aarch64-linux-android)
elseif(ANDROID_ABI STREQUAL "armeabi-v7a")
    set(MARKDOWN_CORE_TRIPLE armv7-linux-androideabi)
elseif(ANDROID_ABI STREQUAL "x86_64")
    set(MARKDOWN_CORE_TRIPLE x86_64-linux-android)
elseif(ANDROID_ABI STREQUAL "x86")
    set(MARKDOWN_CORE_TRIPLE i686-linux-android)
else()
    message(FATAL_ERROR "no Rust target for the Android ABI ${ANDROID_ABI}")
endif()

set(MARKDOWN_CORE_RUST_TARGET "${CMAKE_CURRENT_BINARY_DIR}/rust")
set(MARKDOWN_CORE_PARSER "${MARKDOWN_CORE_RUST_TARGET}/${MARKDOWN_CORE_TRIPLE}/release/libmarkdown_core.a")
file(GLOB_RECURSE MARKDOWN_CORE_RUST_SOURCES CONFIGURE_DEPENDS "${MARKDOWN_CORE_CRATE}/src/*.rs")
add_custom_command(
    OUTPUT "${MARKDOWN_CORE_PARSER}"
    COMMAND cargo rustc --release --lib --crate-type staticlib --target ${MARKDOWN_CORE_TRIPLE}
            --target-dir "${MARKDOWN_CORE_RUST_TARGET}"
    WORKING_DIRECTORY "${MARKDOWN_CORE_CRATE}"
    DEPENDS ${MARKDOWN_CORE_RUST_SOURCES} "${MARKDOWN_CORE_CRATE}/Cargo.toml" "${MARKDOWN_CORE_ROOT}/Cargo.toml"
            "${MARKDOWN_CORE_ROOT}/Cargo.lock"
    COMMENT "Building the parser for ${MARKDOWN_CORE_TRIPLE}"
    VERBATIM)
add_custom_target(markdown_core_parser DEPENDS "${MARKDOWN_CORE_PARSER}")

add_library(markdown_core_kotlin SHARED
            "${MARKDOWN_CORE_ROOT}/packages/kotlin-markdown-core/src/native/markdown_core_kotlin_jni.c")
add_dependencies(markdown_core_kotlin markdown_core_parser)
target_include_directories(markdown_core_kotlin PRIVATE "${MARKDOWN_CORE_CRATE}/include")
target_link_libraries(markdown_core_kotlin PRIVATE "${MARKDOWN_CORE_PARSER}" dl m log)
target_link_options(
    markdown_core_kotlin PRIVATE
    "-Wl,--version-script=${MARKDOWN_CORE_ROOT}/packages/kotlin-markdown-core/src/native/markdown_core_kotlin.map")
target_compile_options(
    markdown_core_kotlin
    PRIVATE $<$<OR:$<C_COMPILER_ID:Clang>,$<C_COMPILER_ID:GNU>>:-Wall>
            $<$<OR:$<C_COMPILER_ID:Clang>,$<C_COMPILER_ID:GNU>>:-Wextra>
            $<$<OR:$<C_COMPILER_ID:Clang>,$<C_COMPILER_ID:GNU>>:-Wno-unused-parameter>
            $<$<OR:$<C_COMPILER_ID:Clang>,$<C_COMPILER_ID:GNU>>:-pedantic>)
set_target_properties(
    markdown_core_kotlin
    PROPERTIES C_STANDARD 99
               C_STANDARD_REQUIRED YES
               C_EXTENSIONS NO
               C_VISIBILITY_PRESET hidden
               POSITION_INDEPENDENT_CODE ON
               OUTPUT_NAME "markdown_core_kotlin")
