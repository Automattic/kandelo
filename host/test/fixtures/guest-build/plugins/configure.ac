AC_INIT([kandelo-plugins], [1.0])
AC_CONFIG_SRCDIR([host.c])
AC_CONFIG_AUX_DIR([build-aux])
AC_CONFIG_MACRO_DIRS([m4])
AM_INIT_AUTOMAKE([foreign -Wall])
AC_PROG_CC
AM_PROG_AR
# Only shared libraries: with an archive too, programs link that.
LT_INIT([dlopen disable-static])
AC_SEARCH_LIBS([dlopen], [dl])
AC_CONFIG_FILES([Makefile])
AC_OUTPUT
