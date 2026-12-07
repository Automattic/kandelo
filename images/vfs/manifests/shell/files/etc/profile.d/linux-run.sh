if [ -n "$HOME" ]; then
  _linux_run_data_dir="${XDG_DATA_HOME:-$HOME/.local/share}"
  case $_linux_run_data_dir in /*) ;; *) _linux_run_data_dir="$HOME/.local/share";; esac
  _linux_run_bin="$_linux_run_data_dir/linux-run/current/bin"
  case :$PATH: in
    *:"$_linux_run_bin":*) ;;
    *) PATH="${PATH:+$PATH:}$_linux_run_bin"; export PATH;;
  esac
  unset _linux_run_bin _linux_run_data_dir
fi
