--TEST--
Bug #79589: TLS unexpected EOF failure
--EXTENSIONS--
openssl
--SKIPIF--
<?php
if (!function_exists('proc_open')) die('skip no proc_open');
?>
--FILE--
<?php
require __DIR__ . '/CertificateGenerator.inc';
require __DIR__ . '/ServerClientTestCase.inc';

$certFile = __DIR__ . '/bug79589.pem.tmp';
$caFile = __DIR__ . '/bug79589-ca.pem.tmp';
$certificateGenerator = new CertificateGenerator();
$certificateGenerator->saveNewCertAsFileWithKey('bug79589', $certFile);
$certificateGenerator->saveCaCert($caFile);

$serverCode = <<<'CODE'
    $context = stream_context_create(['ssl' => ['local_cert' => '%s']]);
    $server = stream_socket_server('tls://127.0.0.1:0', $errno, $errstr,
        STREAM_SERVER_BIND | STREAM_SERVER_LISTEN, $context);
    phpt_notify_server_start($server);

    $request = stream_socket_accept($server, 5);
    stream_set_timeout($request, 5);
    while (($header = fgets($request)) !== false && $header !== "\r\n") {
    }

    // A close-delimited body must survive transport EOF without close_notify.
    fwrite($request, "HTTP/1.0 200 OK\r\nConnection: close\r\n\r\nrelease");
    stream_socket_shutdown($request, STREAM_SHUT_WR);
    fclose($request);
    fclose($server);
CODE;

$clientCode = <<<'CODE'
    $context = stream_context_create(['ssl' => [
        'cafile' => '%s',
        'peer_name' => 'bug79589',
    ]]);
    var_dump(file_get_contents('https://{{ ADDR }}/', false, $context));
CODE;

ServerClientTestCase::getInstance()->run(
    sprintf($clientCode, $caFile),
    sprintf($serverCode, $certFile)
);
?>
--CLEAN--
<?php
@unlink(__DIR__ . '/bug79589.pem.tmp');
@unlink(__DIR__ . '/bug79589-ca.pem.tmp');
?>
--EXPECT--
string(7) "release"
