# npm settings for this image. node/npm/npx arrive from the node
# lazy-archive on first use; the cache lives on the ephemeral /tmp
# scratch mount rather than spending the image's own space, and the
# interactive decoration (funding/audit summaries, progress bar,
# update check) is off.
# Native addons remain explicitly deferred in this initial runtime.
export NODE_OPTIONS="${NODE_OPTIONS:+$NODE_OPTIONS }--no-addons"
if [ -r /etc/ssl/certs/ca-certificates.crt ]; then
  export NODE_EXTRA_CA_CERTS="${NODE_EXTRA_CA_CERTS:-/etc/ssl/certs/ca-certificates.crt}"
fi
export npm_config_cache=/tmp/.npm-cache
export npm_config_registry=https://registry.npmjs.org/
export npm_config_fund=false
export npm_config_audit=false
export npm_config_progress=false
export npm_config_update_notifier=false
export NPM_CONFIG_FUND=false
export NPM_CONFIG_AUDIT=false
export NPM_CONFIG_PROGRESS=false
export NPM_CONFIG_UPDATE_NOTIFIER=false
