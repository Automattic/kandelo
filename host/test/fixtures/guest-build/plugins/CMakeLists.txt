cmake_minimum_required(VERSION 3.30)
project(kandelo_plugins C)

add_executable(host host.c)
# Export the program's symbols to the modules it loads.
set_target_properties(host PROPERTIES ENABLE_EXPORTS ON)
target_link_libraries(host PRIVATE ${CMAKE_DL_LIBS})

add_library(greet MODULE plugin.c)

add_library(counter SHARED counter.c)
set_target_properties(counter PROPERTIES VERSION 1.2.3 SOVERSION 1)
add_executable(use-counter use.c)
target_link_libraries(use-counter PRIVATE counter)

include(GNUInstallDirs)
set_target_properties(use-counter PROPERTIES
  INSTALL_RPATH ${CMAKE_INSTALL_FULL_LIBDIR})
install(TARGETS host greet counter use-counter
  LIBRARY DESTINATION ${CMAKE_INSTALL_LIBDIR})
