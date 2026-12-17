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
echo "CPU rate checks passed\n";
