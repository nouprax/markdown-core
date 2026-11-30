# The JVM's JNI library: the adapter in markdown_core_kotlin_jni.c over the
# parser's C ABI, the static library the Rust crate builds
# (packages/markdown-core-rs), whose path MARKDOWN_CORE_PARSER names and whose
# header is in MARKDOWN_CORE_INCLUDE.
cmake_minimum_required(VERSION 3.22.1)
project(markdown_core_kotlin_jni LANGUAGES C)

find_package(JNI REQUIRED)
find_package(Threads REQUIRED)

add_library(markdown_core_kotlin_jni SHARED markdown_core_kotlin_jni.c)
target_include_directories(markdown_core_kotlin_jni PRIVATE ${JNI_INCLUDE_DIRS} "${MARKDOWN_CORE_INCLUDE}")
target_link_libraries(markdown_core_kotlin_jni PRIVATE "${MARKDOWN_CORE_PARSER}" Threads::Threads ${CMAKE_DL_LIBS})
if(UNIX AND NOT APPLE)
    target_link_libraries(markdown_core_kotlin_jni PRIVATE m)
endif()
set_target_properties(
    markdown_core_kotlin_jni
    PROPERTIES OUTPUT_NAME markdown_core_kotlin
               C_STANDARD 99
               C_STANDARD_REQUIRED YES
               C_EXTENSIONS NO
               C_VISIBILITY_PRESET hidden
               POSITION_INDEPENDENT_CODE ON)
if(APPLE)
    target_link_options(markdown_core_kotlin_jni PRIVATE
                        "-Wl,-exported_symbols_list,${CMAKE_CURRENT_SOURCE_DIR}/markdown_core_kotlin.exports")
elseif(WIN32)
    target_sources(markdown_core_kotlin_jni PRIVATE markdown_core_kotlin.def)
else()
    target_link_options(markdown_core_kotlin_jni PRIVATE
                        "-Wl,--version-script=${CMAKE_CURRENT_SOURCE_DIR}/markdown_core_kotlin.map")
endif()
