# Copyright 2026 The DSA Authors
# SPDX-License-Identifier: Apache-2.0
#
# The link list of the renderer's static archive (dsa_gfx_backend.link): what a program that
# links the archive must also link, one linker argument a line. dsa/graphics/host/sys/build.rs
# reads it and hands each line to the linker as one argument. CMakeLists.txt includes this
# file; test_host_build.py runs it alone (cmake -P link_list.cmake), so a link item the list
# would get wrong is caught without building gfxstream.
#
# The caller sets the global properties DSA_GFX_SYSTEM_LIBRARIES and DSA_GFX_FRAMEWORKS to ""
# first, adds every system link item with dsa_gfx_add_system_library, and then asks for the
# arguments with dsa_gfx_link_arguments.

# A macOS framework the archive's objects need, named once however many libraries link it.
function(dsa_gfx_add_framework name)
    get_property(known GLOBAL PROPERTY DSA_GFX_FRAMEWORKS)
    if(NOT "${name}" IN_LIST known)
        set_property(GLOBAL APPEND PROPERTY DSA_GFX_FRAMEWORKS "${name}")
    endif()
endfunction()

function(dsa_gfx_add_system_library item)
    if(item MATCHES "^-" AND item MATCHES "[ \t]")
        # One link item that names several, as gfxstream writes them: "-ldl -lpthread" on
        # Linux, "-framework AppKit -framework IOSurface" on macOS. The linker takes each as
        # an argument of its own, and the list holds one argument a line, so "-ldl -lpthread"
        # on one line asked the linker for one library of that whole name.
        separate_arguments(words UNIX_COMMAND "${item}")
        set(framework FALSE)
        foreach(word IN LISTS words)
            if(framework)
                dsa_gfx_add_framework("${word}")
                set(framework FALSE)
            elseif(word STREQUAL "-framework")
                set(framework TRUE)
            else()
                dsa_gfx_add_system_library("${word}")
            endif()
        endforeach()
        if(framework)
            message(FATAL_ERROR "the link item \"${item}\" ends in -framework with no name")
        endif()
        return()
    endif()
    if(item MATCHES "^\\$<")
        # Decided when the build is generated: a system library named under a condition.
        if(WIN32)
            set(item "$<$<BOOL:${item}>:${item}.lib>")
        else()
            set(item "$<$<BOOL:${item}>:-l${item}>")
        endif()
    elseif(item MATCHES "^-" OR IS_ABSOLUTE "${item}" OR item MATCHES "[/\\\\]")
        # A linker flag, or a library named by its file.
    elseif(WIN32)
        if(NOT item MATCHES "\\.[Ll][Ii][Bb]$")
            set(item "${item}.lib")
        endif()
    else()
        set(item "-l${item}")
    endif()
    get_property(known GLOBAL PROPERTY DSA_GFX_SYSTEM_LIBRARIES)
    if(NOT "${item}" IN_LIST known)
        set_property(GLOBAL APPEND PROPERTY DSA_GFX_SYSTEM_LIBRARIES "${item}")
    endif()
endfunction()

# The list's arguments, in order: the system libraries, each framework once ("-framework"
# and its name, two arguments), and the language runtimes the archive's code needs. The MSVC
# runtime comes with each object's own default library records.
function(dsa_gfx_link_arguments out)
    get_property(arguments GLOBAL PROPERTY DSA_GFX_SYSTEM_LIBRARIES)
    get_property(frameworks GLOBAL PROPERTY DSA_GFX_FRAMEWORKS)
    foreach(framework IN LISTS frameworks)
        list(APPEND arguments "-framework" "${framework}")
    endforeach()
    # On macOS the Objective-C objects (the Cocoa window, the OpenGL translator's MacNative.m)
    # also call the Objective-C runtime.
    if(APPLE)
        list(APPEND arguments "-lc++" "-lobjc")
    elseif(NOT WIN32)
        # In the order the C++ driver ends every link with: each library only fills what those
        # before it left open. rustc links with -nodefaultlibs and names the C library before
        # the archive, where the linker drops what nothing has asked for yet (--as-needed). On
        # ARM64 the C library's linker script names the dynamic loader that way, and the
        # archive's objects read their stack guard (__stack_chk_guard) from it.
        list(APPEND arguments "-lstdc++" "-lm" "-lgcc" "-lc")
    endif()
    set(${out} "${arguments}" PARENT_SCOPE)
endfunction()

# Run alone (cmake -DDSA_GFX_LINK_PLATFORM=linux|macos|windows -DDSA_GFX_LINK_ITEMS=... -P
# link_list.cmake): prints the arguments the given link items make for that platform, one a
# line, for test_host_build.py.
if(CMAKE_SCRIPT_MODE_FILE STREQUAL CMAKE_CURRENT_LIST_FILE)
    set(APPLE FALSE)
    set(WIN32 FALSE)
    if(DSA_GFX_LINK_PLATFORM STREQUAL "macos")
        set(APPLE TRUE)
    elseif(DSA_GFX_LINK_PLATFORM STREQUAL "windows")
        set(WIN32 TRUE)
    elseif(NOT DSA_GFX_LINK_PLATFORM STREQUAL "linux")
        message(FATAL_ERROR "DSA_GFX_LINK_PLATFORM is linux, macos or windows")
    endif()
    set_property(GLOBAL PROPERTY DSA_GFX_SYSTEM_LIBRARIES "")
    set_property(GLOBAL PROPERTY DSA_GFX_FRAMEWORKS "")
    foreach(item IN LISTS DSA_GFX_LINK_ITEMS)
        dsa_gfx_add_system_library("${item}")
    endforeach()
    dsa_gfx_link_arguments(arguments)
    list(JOIN arguments "\n" text)
    message(STATUS "LINK LIST BEGIN\n${text}\nLINK LIST END")
endif()
