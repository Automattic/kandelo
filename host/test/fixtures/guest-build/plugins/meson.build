project('kandelo-plugins', 'c')

dl = dependency('dl')

# export_dynamic: export the program's symbols to the modules it loads.
executable('host', 'host.c', dependencies: dl, export_dynamic: true,
  install: true)

shared_module('greet', 'plugin.c', install: true)

# library() defaults to shared.
counter = library('counter', 'counter.c', version: '1.2.3', install: true)
executable('use-counter', 'use.c', link_with: counter, install: true,
  install_rpath: get_option('prefix') / get_option('libdir'))
