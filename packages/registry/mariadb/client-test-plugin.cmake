# Only the upstream client test loads this example authentication plugin.
# The normal server and Connector/C plugin selections stay static.
add_library(qa_auth_client MODULE
    "${CMAKE_SOURCE_DIR}/plugin/auth_examples/qa_auth_client.c")
target_include_directories(qa_auth_client BEFORE PRIVATE
    "${CMAKE_BINARY_DIR}/include"
    "${CMAKE_SOURCE_DIR}/include")
target_compile_definitions(qa_auth_client PRIVATE MYSQL_DYNAMIC_PLUGIN)
target_compile_options(qa_auth_client PRIVATE -fvisibility=default)
target_link_options(qa_auth_client PRIVATE
    "LINKER:--export=_mysql_client_plugin_declaration_")
set_target_properties(qa_auth_client PROPERTIES PREFIX "" SUFFIX ".so")
add_dependencies(qa_auth_client GenError)

# The client exports exactly the program bindings of the module it loads.
set(qa_auth_imports "${CMAKE_CURRENT_BINARY_DIR}/qa_auth_client.imports")
set(qa_auth_response "${CMAKE_CURRENT_BINARY_DIR}/qa_auth_client.rsp")
set(qa_auth_link_script "${CMAKE_CURRENT_LIST_DIR}/side-module-link-options.cmake")
add_custom_command(
    OUTPUT "${qa_auth_response}"
    BYPRODUCTS "${qa_auth_imports}"
    COMMAND ${KANDELO_XTASK_COMMAND} side-module-imports
        "$<TARGET_FILE:qa_auth_client>" -o "${qa_auth_imports}"
    COMMAND "${CMAKE_COMMAND}" "-DIMPORTS=${qa_auth_imports}"
        "-DRESPONSE=${qa_auth_response}" -P "${qa_auth_link_script}"
    DEPENDS qa_auth_client "${qa_auth_link_script}"
    VERBATIM)
add_custom_target(qa_auth_client_link_options DEPENDS "${qa_auth_response}")
add_dependencies(mariadb-client-test qa_auth_client_link_options)
target_link_options(mariadb-client-test PRIVATE "@${qa_auth_response}")
set_property(TARGET mariadb-client-test APPEND PROPERTY LINK_DEPENDS "${qa_auth_response}")
