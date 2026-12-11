import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import { installProductManifest } from "./product-manifest";
import type { DinitService } from "./dinit-image-helpers";

export const SMTP_CAPTURE_DIR = "/var/mail/smtp-capture";
export const SMTP_CAPTURE_PORT = 1025;

export function populateSmtpCaptureConfig(fs: VfsImageFilesystem): void {
  installProductManifest(fs, "smtp-capture");
}

export function smtpCaptureService(): DinitService {
  return {
    name: "smtp-capture",
    type: "process",
    command: "/bin/sh /usr/bin/start-msmtpd",
    logfile: "/var/log/smtp-capture.log",
    restart: false,
  };
}

export function wordpressSmtpCaptureMuPlugin(): string {
  return `<?php
add_action('phpmailer_init', function($phpmailer) {
    $phpmailer->isSMTP();
    $phpmailer->Host = '127.0.0.1';
    $phpmailer->Port = ${SMTP_CAPTURE_PORT};
    $phpmailer->SMTPAuth = false;
    $phpmailer->SMTPAutoTLS = false;
    $phpmailer->Timeout = 5;
});
add_filter('wp_mail_from', function() {
    return 'wordpress@kandelo.local';
});
add_filter('wp_mail_from_name', function() {
    return 'Kandelo WordPress Demo';
});
add_filter('http_request_args', function($args) {
    $ca_file = '/etc/ssl/certs/ca-certificates.crt';
    if (is_readable($ca_file)) {
        $args['sslcertificates'] = $ca_file;
    }
    return $args;
});
add_filter('wp_admin_canonical_url', function($url) {
    $home_path = wp_parse_url(home_url('/'), PHP_URL_PATH);
    if (!$home_path || '/' === $home_path) {
        return $url;
    }

    $prefix = rtrim($home_path, '/');
    $parts = wp_parse_url($url);
    if (empty($parts['path']) || 0 === strpos($parts['path'], $prefix . '/')) {
        return $url;
    }

    $rebuilt = '';
    if (!empty($parts['scheme'])) {
        $rebuilt .= $parts['scheme'] . '://';
    }
    if (!empty($parts['host'])) {
        $rebuilt .= $parts['host'];
    }
    if (!empty($parts['port'])) {
        $rebuilt .= ':' . $parts['port'];
    }
    $rebuilt .= $prefix . '/' . ltrim($parts['path'], '/');
    if (!empty($parts['query'])) {
        $rebuilt .= '?' . $parts['query'];
    }
    return $rebuilt;
});
if (!defined('DISALLOW_FILE_MODS')) define('DISALLOW_FILE_MODS', true);
`;
}
