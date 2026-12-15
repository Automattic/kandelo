dnl A small autoconf project for the in-thread kernel workload benchmark.
dnl It has no compiler checks, so it runs on a shell-and-tools image: program
dnl searches walk PATH (stat), file tests, and config.status rewrites files
dnl with sed and awk (fork, exec, open, read, write, close).
AC_INIT([kbench], [1.0])
AC_CONFIG_SRCDIR([Makefile.in])
dnl AC_PROG_INSTALL and AC_PROG_MKDIR_P need automake's install-sh.
AC_PATH_PROGS([INSTALL], [install ginstall])
AC_PATH_PROG([MKDIR], [mkdir])
AC_PROG_AWK
AC_PROG_GREP
AC_PROG_EGREP
AC_PROG_FGREP
AC_PROG_SED
AC_PROG_LN_S
AC_PROG_MAKE_SET
AC_CHECK_PROGS([TAR], [gtar tar], [none])
AC_PATH_PROGS([SHELL_PATH], [bash sh])
m4_foreach_w([prog], [ls cat cp mv rm chmod sort uniq wc head tail tr cut date expr env find xargs diff cmp tee touch basename dirname printf],
  [AC_PATH_PROG(m4_toupper(prog)[_PATH], prog)])
m4_foreach_w([prog], [gperf bison yacc flex doxygen dot pandoc xmllint python3 perl ruby node git svn hg pkg-config ccache distcc gdb valgrind],
  [AC_CHECK_PROG(m4_toupper(m4_translit(prog, [-], [_]))[_FOUND], prog, [yes], [no])])
AC_CHECK_FILES([/etc/passwd /bin/sh /usr/bin/env /nonexistent/file])
AC_ARG_ENABLE([feature-a], [AS_HELP_STRING([--enable-feature-a], [an option])], [], [enable_feature_a=no])
AC_ARG_WITH([thing], [AS_HELP_STRING([--with-thing], [an option])], [], [with_thing=check])
AC_SUBST([KBENCH_EXTRA], ["$enable_feature_a-$with_thing"])
AC_CONFIG_FILES([Makefile sub/a.mk sub/b.mk sub/c.mk sub/d.mk sub/e.mk sub/f.mk sub/g.mk sub/h.mk])
AC_OUTPUT
