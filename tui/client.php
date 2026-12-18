<?php
declare(strict_types=1);

// Доступ только к закрытому локальному сокету того же пользователя.
final class Offline extends RuntimeException {}
final class Incompatible extends RuntimeException {}

function valid(bool $ok): void
{
    if (!$ok) {
        throw new Incompatible();
    }
}

function number(mixed $value, int $max = PHP_INT_MAX): int
{
    valid(is_int($value) && $value >= 0 && $value <= $max);
    return $value;
}

function queryDaemon(string $path, string $method, int $deadline): array
{
    clearstatcache(true);
    $dir = dirname($path);
    $owner = posix_geteuid();
    $parent = @lstat($dir);
    $node = @lstat($path);
    if (!$parent || !$node || realpath($dir) !== $dir ||
        $parent['uid'] !== $owner || $node['uid'] !== $owner ||
        $parent['mode'] !== 0040700 || $node['mode'] !== 0140600 ||
        $node['nlink'] !== 1 || hrtime(true) >= $deadline) {
        throw new Offline();
    }
    $socket = @socket_create(AF_UNIX, SOCK_STREAM, 0);
    if (!$socket) {
        throw new Offline();
    }
    try {
        $request = json_encode(['jsonrpc'=>'2.0', 'method'=>$method, 'id'=>1], JSON_THROW_ON_ERROR)."\n";
        if (!@socket_set_nonblock($socket) || !@socket_connect($socket, $path) ||
            @socket_send($socket, $request, strlen($request), MSG_NOSIGNAL) !== strlen($request)) {
            throw new Offline();
        }
        $body = '';
        while (!str_contains($body, "\n")) {
            $left = intdiv($deadline - hrtime(true), 1000);
            $read = [$socket];
            $write = $except = null;
            if ($left <= 0 || @socket_select($read, $write, $except, 0, min($left, 999999)) !== 1) {
                throw new Offline();
            }
            $chunk = @socket_read($socket, 4096);
            if ($chunk === false || $chunk === '') {
                throw new Offline();
            }
            $body .= $chunk;
            valid(strlen($body) <= 65536);
        }
        valid(strpos($body, "\n") === strlen($body) - 1);
        $reply = json_decode($body, true, 12, JSON_THROW_ON_ERROR);
        valid(is_array($reply) && count($reply) === 3 && ($reply['jsonrpc'] ?? null) === '2.0'
            && ($reply['id'] ?? null) === 1 && is_array($reply['result'] ?? null));
        return $reply['result'];
    } finally {
        socket_close($socket);
    }
}

function resources(array $r): array
{
    $memory = [];
    foreach (['memory_available_kib','memory_total_kib','daemon_rss_kib'] as $key) {
        $memory[] = $r[$key] === null ? '—' : round(number($r[$key]) / 1024, 1);
    }
    $psi = [];
    foreach (['cpu','memory','io'] as $key) {
        $v = $r["psi_{$key}_some_avg10"];
        valid($v === null || ((is_float($v) || is_int($v)) && $v >= 0 && $v <= 100));
        $psi[] = $v === null ? '—' : round($v, 2).'%';
    }
    $states = ['unknown'=>'нет оценки', 'normal'=>'норма', 'pressure'=>'нагрузка', 'critical'=>'критично'];
    valid($r['governor_enforcement'] === false && isset($states[$r['pressure_state']]));
    return ["Доступно $memory[0] из $memory[1] МиБ · демон $memory[2] МиБ",
            'PSI за 10 с · CPU / память / I/O   '.implode('   ', $psi).' · '.$states[$r['pressure_state']]];
}

// Сравниваем только два соседних снимка и тот же экземпляр процесса.
function processTickRate(?int $before, int $current, int $elapsedNs): ?float
{
    if ($before === null || $current < $before || $elapsedNs < 500_000_000 || $elapsedNs > 10_000_000_000) {
        return null;
    }
    return ($current - $before) * 1_000_000_000.0 / $elapsedNs;
}

function processes(array $p, array &$previous, int $now): array
{
    valid(is_bool($p['truncated']) && is_array($p['rows']) && array_is_list($p['rows']) && count($p['rows']) <= 64);
    // Проверяем счётчик до обновления предыдущего снимка CPU.
    $minerNames = number(array_key_exists('miner_name_matches', $p) ? $p['miner_name_matches'] : 0, 4096);
    $lines = [];
    $rates = [];
    $current = [];
    $elapsed = $now - ($previous['at'] ?? $now);
    foreach ($p['rows'] as $row) {
        valid(is_string($row['name']) && strlen($row['name']) <= 256);
        $pid = number($row['pid']);
        $key = $pid.':'.number($row['start_ticks']);
        valid(!isset($current[$key]));
        $ticks = number($row['cpu_ticks']);
        $rate = processTickRate($previous['ticks'][$key] ?? null, $ticks, $elapsed);
        $current[$key] = $ticks;
        $rates[] = $rate;
        $name = preg_replace('/[^\p{L}\p{N}._+ -]/u', '?', $row['name']);
        $lines[] = sprintf('%7d   %10d   %12s   %s', $pid,
            number($row['rss_pages']), $rate === null ? '—' : sprintf('%.1F', $rate),
            mb_substr($name, 0, 32, 'UTF-8'));
    }
    $previous = ['at' => $now, 'ticks' => $current];
    $order = array_keys($rates);
    // Наблюдавшиеся процессы впереди; при равенстве сохраняем порядок RSS.
    usort($order, static fn(int $a, int $b): int =>
        (($rates[$b] ?? -1.0) <=> ($rates[$a] ?? -1.0)) ?: ($a <=> $b));
    $cpuLines = array_map(static fn(int $i): string => $lines[$i], $order);
    return ['PID       RSS (стр.)    CPU (тиков/с)   Имя',
            'Строк '.count($lines).' · пропущено '.number($p['skipped']).($p['truncated'] ? ' · неполный снимок' : '').
            ($minerNames > 0 ? ' · имена для проверки: '.$minerNames : ''),
            $lines, $cpuLines];
}

function network(array $n): array
{
    $lines = [];
    foreach (['tcp','tcp6','udp','udp6'] as $key) {
        $row = $n[$key];
        $label = strtoupper($key);
        $state = $row['status'];
        if (in_array($state, ['unavailable','invalid_header'], true)) {
            $lines[] = "$label   нет данных";
            continue;
        }
        valid(in_array($state, ['ok','partial'], true) && is_bool($row['truncated']));
        $count = number($row['observed'], 512);
        $bad = number($row['malformed'], 512);
        valid($count + $bad <= 512 && ($state === 'partial') === ($bad > 0 || $row['truncated']));
        $line = "$label   всего $count";
        if (str_starts_with($key, 'tcp')) {
            $listen = number($row['listening'], 512);
            $active = number($row['established'], 512);
            valid($listen + $active + number($row['other'], 512) === $count);
            $line .= " · слушают $listen · установлено $active";
        }
        $lines[] = $line.($state === 'partial' ? ' · неполно' : '');
    }
    return $lines;
}

function history(array $h, array &$recent): array
{
    valid($h['version'] === 1);
    $states = ['disabled'=>'Хранение выключено', 'pending'=>'Ожидание первого снимка',
        'unavailable'=>'Хранилище недоступно', 'no_data'=>'Нет данных'];
    if (isset($states[$h['status']])) {
        return [$states[$h['status']]];
    }
    valid(in_array($h['status'], ['ok','partial'], true));
    $at = number($h['observed_at'], 253402300799);
    $count = number($h['retained'], 1440);
    valid($count > 0 && ($h['tcp'] !== null || $h['udp'] !== null));
    $tcp = $h['tcp'] === null ? '—' : number($h['tcp'], 1024);
    $udp = $h['udp'] === null ? '—' : number($h['udp'], 1024);
    $recent[$at] = gmdate('d.m H:i:s', $at)." UTC · TCP $tcp · UDP $udp".($h['status'] === 'partial' ? ' · неполно' : '');
    $recent = array_slice($recent, -12, null, true);
    $age = time() - $at;
    return ["В базе $count / 1440 · ".($age < 0 ? 'проверьте часы' : ($age > 120 ? 'устарело · ' : '')."$age с назад"),
        ...array_values(array_reverse($recent))];
}

function snapshot(string $path, array &$recent, array &$previousProcesses): array
{
    $end = hrtime(true) + 900_000_000;
    $s = queryDaemon($path, 'system.status', $end);
    valid($s['version'] === '0.1.0' && $s['monitoring'] === 'process_snapshot' && $s['automatic_response'] === false);
    return [
        'status' => 'lsecd 0.1.0 · работает '.number($s['uptime_seconds']).' с · автореакция выкл.',
        'load' => resources(queryDaemon($path, 'system.resources', $end)),
        'proc' => processes(queryDaemon($path, 'process.list', $end), $previousProcesses, hrtime(true)),
        'net' => network(queryDaemon($path, 'network.summary', $end)),
        'history' => history(queryDaemon($path, 'observation.summary', $end), $recent),
    ];
}
