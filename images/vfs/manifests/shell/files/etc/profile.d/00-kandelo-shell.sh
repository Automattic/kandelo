# The demo account's interactive shell identity. login sets HOME/USER/
# LOGNAME/PATH from /etc/passwd already; this fills in the rest.
if [ "${HOME:-}" = /home/maker ]; then
  export PS1='\u@\h:\W\$ '
  export HISTFILE="$HOME/.bash_history"
  export TMPDIR=/tmp
  export LANG=en_US.UTF-8
  export TERM=xterm-256color
  export SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
  export SSL_CERT_DIR=/etc/ssl/certs
fi
