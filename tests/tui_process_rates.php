<?php
declare(strict_types=1);
require __DIR__.'/../tui/client.php';

function expectRate(array $view, string $value): void
{
    if (!preg_match('/\s'.preg_quote($value, '/').'\s+worker$/u', $view[2][0])) {
        throw new RuntimeException('Unexpected CPU rate: '.$view[2][0]);
    }
}

function frame(int $start, int $ticks): array
{
    return ['truncated'=>false, 'skipped'=>0, 'rows'=>[
        ['pid'=>42, 'start_ticks'=>$start, 'cpu_ticks'=>$ticks, 'name'=>'worker', 'rss_pages'=>10],
    ]];
}

$prev = [];
expectRate(processes(frame(123, 80), $prev, 1_000_000_000), '—');
expectRate(processes(frame(123, 101), $prev, 4_000_000_000), '7.0');
expectRate(processes(frame(123, 101), $prev, 7_000_000_000), '0.0');
expectRate(processes(frame(456, 400), $prev, 10_000_000_000), '—');
expectRate(processes(frame(456, 1), $prev, 13_000_000_000), '—');
expectRate(processes(frame(456, 31), $prev, 25_000_000_000), '—');
processes(['truncated'=>false, 'skipped'=>0, 'rows'=>[]], $prev, 28_000_000_000);
expectRate(processes(frame(456, 50), $prev, 31_000_000_000), '—');
$prev = [];
$base = ['truncated'=>true, 'skipped'=>0, 'rows'=>[
    ['pid'=>1, 'name'=>'rss-leader', 'start_ticks'=>2, 'cpu_ticks'=>10, 'rss_pages'=>1000],
    ['pid'=>2, 'name'=>'burst', 'start_ticks'=>3, 'cpu_ticks'=>10, 'rss_pages'=>900],
    ['pid'=>3, 'name'=>'steady', 'start_ticks'=>4, 'cpu_ticks'=>10, 'rss_pages'=>800],
    ['pid'=>4, 'name'=>'new-process', 'start_ticks'=>5, 'cpu_ticks'=>10, 'rss_pages'=>700],
]];
processes($base, $prev, 1_000_000_000);
$base['rows'][1]['cpu_ticks'] += 300;
$base['rows'][2]['cpu_ticks'] += 300;
$base['rows'][3]['start_ticks']++;
[, , $rssRows, $cpuRows] = processes($base, $prev, 4_000_000_000);
$names = static fn(array $lines): array => array_map(static fn(string $line): string => substr($line, strrpos($line, ' ') + 1), $lines);
if ($names($rssRows) !== ['rss-leader', 'burst', 'steady', 'new-process'] ||
    $names($cpuRows) !== ['burst', 'steady', 'rss-leader', 'new-process']) {
    throw new RuntimeException('Unexpected process ordering');
}
$prev = [];
foreach ([[], ['miner_name_matches'=>0], ['miner_name_matches'=>2]] as $fields) {
    $observed = processes(frame(123, 80) + $fields, $prev, 7_000_000_000);
    $expected = ($fields['miner_name_matches'] ?? 0) > 0;
    if (str_contains($observed[1], 'имена для проверки: 2') !== $expected) {
        throw new RuntimeException('Unexpected passive match hint');
    }
}
foreach ([-1, 4097, '2', null] as $invalid) {
    $before = $prev;
    try {
        processes(frame(456, 400) + ['miner_name_matches'=>$invalid], $prev, 8_000_000_000);
        throw new RuntimeException('Invalid passive match count accepted');
    } catch (Incompatible) {
        if ($prev !== $before) {
            throw new RuntimeException('Rejected frame modified the CPU history');
        }
    }
}
echo "CPU rate, ordering and passive name hint checks passed\n";
