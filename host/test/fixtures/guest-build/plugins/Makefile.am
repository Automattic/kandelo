ACLOCAL_AMFLAGS = -I m4

bin_PROGRAMS = host use-counter
host_SOURCES = host.c
# Export the program's symbols to the modules it loads.
host_LDFLAGS = -export-dynamic

# A dlopen module: built shared, as greet.so.
pkglib_LTLIBRARIES = greet.la
greet_la_SOURCES = plugin.c
greet_la_LDFLAGS = -module -avoid-version

# An ordinary shared library, and a program linked against it.
lib_LTLIBRARIES = libcounter.la
libcounter_la_SOURCES = counter.c
libcounter_la_LDFLAGS = -version-info 3:1:2
use_counter_SOURCES = use.c
use_counter_LDADD = libcounter.la

EXTRA_DIST = CMakeLists.txt meson.build
