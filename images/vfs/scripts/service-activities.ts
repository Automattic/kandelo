import { installProductManifest } from "./product-manifest";
import type { KandeloImageFs } from "../lib/kandelo-image-fs";
import { writeVfsFile } from "./vfs-image-helpers";
import { addSyslogService, renderService, SYSLOG_DINIT_SERVICE } from "./dinit-image-helpers";
import { parseComputerServices } from "../../../web-libs/kandelo-session/src/computer-services";
import type { DemoGuideConfig } from "../../../web-libs/kandelo-session/src/demo-config";

export interface ServiceActivity {
  target: string;
  port: number;
  title?: string;
  shortcuts?: DemoGuideConfig;
}

export function installServiceActivities(fs: KandeloImageFs, activities: readonly ServiceActivity[], control: Uint8Array, preflight = "", syslogd?: Uint8Array): void {
  const files = renderServiceActivityFiles(activities, preflight, syslogd !== undefined);
  for (const activity of activities) fs.stat(`/etc/dinit.d/${activity.target}`);
  installProductManifest(fs, "service-activities#layout");
  const bytes = (text: string) => new TextEncoder().encode(text);
  installProductManifest(fs, "service-activities#control", {
    services: bytes(files.services),
    control,
  });
  if (syslogd !== undefined) {
    const syslogService = addSyslogService(fs, { binary: syslogd });
    writeVfsFile(fs, `/etc/dinit.d/${syslogService.name}`, renderService(syslogService));
    for (const activity of activities) {
      const path = `/etc/dinit.d/${activity.target}`;
      const current = new TextDecoder().decode(fs.readFile(path));
      const updated = withSyslogWait(current);
      if (updated !== current) writeVfsFile(fs, path, updated);
    }
  }
  installProductManifest(fs, "service-activities#scripts", {
    machine: bytes(files.machine),
    helper: bytes(files.helper),
    init: bytes(files.init),
  });
}

export function withSyslogWait(current: string): string {
  if (/^waits-for = syslogd$/m.test(current)) return current;
  return `${current.endsWith("\n") ? current : `${current}\n`}waits-for = ${SYSLOG_DINIT_SERVICE.name}\n`;
}

export function renderServiceActivityFiles(
  activities: readonly ServiceActivity[],
  preflight: string,
  syslog: boolean,
) {
  if (!activities.length || new Set(activities.map(activity => activity.target)).size !== activities.length) throw new Error("Service activities must be nonempty and unique");
  for (const activity of activities) {
    if (!/^[a-z][a-z0-9-]{0,63}$/.test(activity.target) || !Number.isInteger(activity.port) || activity.port < 1 || activity.port > 65535) throw new Error("Invalid service activity");
  }
  const targets = activities.map(activity => activity.target).join(" ");
  const ports = activities.map(activity => `  ${activity.target}) port=${activity.port} ;;`).join("\n");
  const services = parseComputerServices(JSON.stringify({ version: 1, services: activities.map(activity => ({
    id: activity.target, title: activity.title ?? activity.target, port: activity.port,
    ...(activity.shortcuts ? { shortcuts: activity.shortcuts } : {}),
  })) }));
  // Both machine and each activity wait for syslogd. A failed logger must
  // still let the services start.
  const machine = `type = internal\nrestart = false\n${syslog ? `waits-for = ${SYSLOG_DINIT_SERVICE.name}\n` : ""}`;
  const helper = `#!/bin/sh
set -eu
action=\${1:-}
target=\${2:-}
case "$action" in
  list|inspect) [ "$#" = 1 ] || exit 2 ;;
  start|stop|enable|disable|status) [ "$#" = 2 ] || exit 2 ;;
  *) echo 'Use list, inspect, start, stop, enable, disable, or status' >&2; exit 2 ;;
esac
if [ "$(id -u)" != 0 ]; then echo 'Service helper requires its delegated credentials' >&2; exit 1; fi
control() { /sbin/dinitctl -p /run/kandelo-services/dinitctl "$@"; }
if [ "$action" = list ] || [ "$action" = inspect ]; then
  machine=0
  if [ "$action" = inspect ]; then machine=1; fi
  enabled=-
  if [ -f /etc/kandelo/enabled-service ]; then enabled=$(cat /etc/kandelo/enabled-service); fi
  case "$enabled" in ${activities.map(activity => activity.target).join("|")}|-) ;; *) echo 'Invalid enabled service configuration' >&2; exit 1 ;; esac
  snapshot=$(control list)
  printf '%s\\n' "$snapshot" | awk -v targets='${targets}' -v machine="$machine" -v enabled="$enabled" '
    {
      split(substr($0, 12), fields, " ")
      state = "unknown"
      if (substr($0, 5, 2) == "<<") state = "starting"
      else if (substr($0, 5, 2) == ">>") state = "stopping"
      else if (substr($0, 3, 1) == "+") state = "running"
      else if (substr($0, 3, 1) == "s") state = "skipped"
      else if (substr($0, 8, 1) == "X") state = "failed"
      else if (substr($0, 8, 1) == "-") state = "stopped"
      states[fields[1]] = state
    }
    END {
      if (machine) printf "KANDELO_SERVICES\\t1\\n"
      else printf "%-24s %-12s %s\\n", "ACTIVITY", "STATE", "NEXT BOOT"
      count = split(targets, activities, " ")
      for (activityIndex = 1; activityIndex <= count; activityIndex++) {
        activity = activities[activityIndex]
        if (machine) printf "%s\\t%s\\t%s\\n", activity, (activity in states ? states[activity] : "not-loaded"), (activity == enabled ? "enabled" : "disabled")
        else printf "%-24s %-12s %s\\n", activity, (activity in states ? states[activity] : "not-loaded"), (activity == enabled ? "enabled" : "disabled")
      }
    }'
  exit
fi
case "$target" in
${ports}
  *) echo 'Unknown service activity' >&2; exit 2 ;;
esac
case "$action" in
  start)
    ${preflight}
    # A boot service may still be STARTING. is-started skips it and lets
    # both websites race for the same port. Stop every competing target;
    # remember only targets dinit intended to run for failure recovery.
    snapshot=$(control list)
    stopped=$(printf '%s\\n' "$snapshot" | awk -v targets='${targets}' -v target="$target" '
      BEGIN { count = split(targets, names, " "); for (i = 1; i <= count; i++) declared[names[i]] = 1 }
      {
        split(substr($0, 12), fields, " ")
        name = fields[1]
        if (name in declared && name != target && substr($0, 7, 1) == " ") print name
      }')
    for other in ${targets}; do
      if [ "$other" != "$target" ]; then control stop --ignore-unstarted "$other"; fi
    done
    if ! control start "$target"; then
      for other in $stopped; do control start "$other" || echo "Could not restore $other" >&2; done
      exit 1
    fi
    # Bound failed connections and the retry window separately. A response
    # may need to boot and render an application, even after nginx has bound.
    /usr/bin/curl --fail --silent --show-error --retry 30 --retry-connrefused --retry-delay 1 \
      --retry-max-time 40 --connect-timeout 3 --max-time 35 --output /dev/null "http://127.0.0.1:$port/"
    control is-started "$target"
    ;;
  stop) control stop --ignore-unstarted "$target" ;;
  status) control status "$target" ;;
  enable)
    ${preflight}
    printf '%s\\n' "$target" > /etc/kandelo/enabled-service.pending
    sync
    mv /etc/kandelo/enabled-service.pending /etc/kandelo/enabled-service
    sync
    ;;
  disable)
    if [ -f /etc/kandelo/enabled-service ] && [ "$(cat /etc/kandelo/enabled-service)" = "$target" ]; then
      printf '%s\\n' - > /etc/kandelo/enabled-service.pending
      sync
      mv /etc/kandelo/enabled-service.pending /etc/kandelo/enabled-service
      sync
    fi
    ;;
esac
`;
  const init = `#!/bin/sh
set -eu
target=\${1:-}
case "$target" in
${ports}
  *) echo 'Unknown initial service activity' >&2; exit 2 ;;
esac
${preflight}
previous=
if [ -f /etc/kandelo/initial-service ]; then previous=$(cat /etc/kandelo/initial-service); fi
if [ "$previous" != "$target" ]; then
  /usr/bin/kandelo-service enable "$target"
  printf '%s\\n' "$target" > /etc/kandelo/initial-service
  sync
fi
enabled=$(cat /etc/kandelo/enabled-service)
case "$enabled" in
${ports}
  -) exec /sbin/dinit --container -p /run/kandelo-services/dinitctl machine ;;
  *) echo 'Invalid enabled service configuration' >&2; exit 2 ;;
esac
target=$enabled
${preflight}
exec /sbin/dinit --container -p /run/kandelo-services/dinitctl machine "$enabled"
`;
  return { services: JSON.stringify({ version: 1, services }), machine, helper, init };
}
