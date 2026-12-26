/** Must match --port in images/vfs/manifests/products/smtp-capture/files/usr/bin/start-msmtpd. */
export const SMTP_CAPTURE_PORT = 1025;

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
