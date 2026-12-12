--TEST--
Bug #65538: SSL context "cafile" disallows URL stream wrappers
--EXTENSIONS--
openssl
pcntl
posix
--INI--
allow_url_fopen=1
--SKIPIF--
<?php
require __DIR__ . '/../../standard/tests/http/server.inc';
http_server_skipif();
if (!function_exists('proc_open')) die('skip no proc_open');
?>
--FILE--
<?php
require __DIR__ . '/../../standard/tests/http/server.inc';
require __DIR__ . '/CertificateGenerator.inc';
require __DIR__ . '/ServerClientTestCase.inc';

$certFile = __DIR__ . '/bug65538_002.pem.tmp';
$certificateGenerator = new CertificateGenerator();
$certificateGenerator->saveNewCertAsFileWithKey('bug65538_002', $certFile);
$ca = $certificateGenerator->getCaCert();
['pid' => $pid, 'uri' => $caUri] = http_server([
    'data://text/plain,' . rawurlencode(
        "HTTP/1.0 200 OK\r\nContent-Length: " . strlen($ca) . "\r\n\r\n" . $ca
    ),
]);

$serverCode = <<<'CODE'
    $context = stream_context_create(['ssl' => ['local_cert' => '%s']]);
    $server = stream_socket_server('tls://127.0.0.1:0', $errno, $errstr,
        STREAM_SERVER_BIND | STREAM_SERVER_LISTEN, $context);
    phpt_notify_server_start($server);

    $request = @stream_socket_accept($server, 5);
    if ($request) {
        fwrite($request, "HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nOK");
        fclose($request);
    }
    fclose($server);
CODE;

$clientCode = <<<'CODE'
    $context = stream_context_create(['ssl' => [
        'cafile' => '%s',
        'peer_name' => 'bug65538_002',
    ]]);
    var_dump(file_get_contents('https://{{ ADDR }}/', false, $context));
CODE;

try {
    ServerClientTestCase::getInstance()->run(
        sprintf($clientCode, $caUri),
        sprintf($serverCode, $certFile)
    );
} finally {
    http_server_kill($pid);
}
?>
--CLEAN--
<?php
@unlink(__DIR__ . '/bug65538_002.pem.tmp');
?>
--EXPECTF--
Warning: remote cafile streams are disabled for security purposes in %s on line %d

Warning: file_get_contents(): Failed to enable crypto in %s on line %d

Warning: file_get_contents(%s): Failed to open stream: operation failed in %s on line %d
bool(false)
