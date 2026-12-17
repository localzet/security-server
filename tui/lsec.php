<?php
declare(strict_types=1);

use localzet\Console\Tui\Dashboard;
use localzet\Console\Tui\Terminal;

if (PHP_SAPI !== 'cli') {
    exit(1);
}
if (PHP_VERSION_ID < 80401 || !extension_loaded('mbstring') || !extension_loaded('sockets')
    || !extension_loaded('posix') || !extension_loaded('pcntl') || !function_exists('shell_exec')) {
    fwrite(STDERR, "Нужен PHP CLI 8.4.1+ с mbstring, sockets, posix, pcntl и shell_exec.\n");
    exit(2);
}
if (posix_geteuid() === 0 || posix_getuid() !== posix_geteuid()) {
    fwrite(STDERR, "Запустите клиент от обычного пользователя без повышения прав.\n");
    exit(2);
}
$path = $argv[1] ?? '';
if (!str_starts_with($path, '/') || strlen($path) > 107 || $argc > 3 || ($argc === 3 && $argv[2] !== '--once')) {
    fwrite(STDERR, "Запуск: php tui/lsec.php /полный/путь/lsecd.sock [--once]\n");
    exit(2);
}
$once = $argc === 3;
foreach ([
    'Terminal'=>'1940f456afa36a1823c156af95ef082aa264d18056fcad8fe8b60432a8346c0a',
    'Dashboard'=>'be56d97a771c27e79cb5aba0c2d4582065d718e2b3bb72cd26aa61c63df41c7b',
    'Theme'=>'34b5edc6697c4e714df8dcc8fe125dc32b18c957f706f0b1a5f77d29c4bd7ad5',
    'Utf8'=>'4c81948f98d3e7c9aa2898b536740cc26d4cee72863eb764fe406f2f64539922',
] as $name => $hash) {
    $file = __DIR__."/../vendor/Console/src/Tui/$name.php";
    if (@hash_file('sha256', $file) !== $hash) {
        fwrite(STDERR, "Установите проверенную ревизию Localzet Console по инструкции в tui/README.md.\n");
        exit(2);
    }
    require $file;
}
require __DIR__.'/client.php';

function screen(Dashboard $ui, array $data, int $tab, int $page, bool $cpuSort, int $w, int $h): array
{
    $title = 'Localzet Security Server  /  только чтение';
    $footer = '1 Обзор   2 Процессы   3 История   R Обновить   Q Выход';
    if ($w < 64 || $h < 15) {
        return ['Нужно 64 × 15 · Q выход'];
    }
    if (isset($data['error'])) {
        return $ui->render($title, [], ['Связь'=>[$data['error']]], $footer, $w, $h);
    }
    [$header, $info, $rssRows, $cpuRows] = $data['proc'];
    $rows = $cpuSort ? $cpuRows : $rssRows;
    $sort = $cpuSort ? 'Сортировка: CPU' : 'Сортировка: RSS';
    $size = $h - 8;
    $pages = max(1, (int)ceil(count($rows) / $size));
    $index = $page % $pages;
    $sections = match ($tab) {
        2 => ["Процессы · $sort · S сменить · N далее · ".($index+1)."/$pages"=>[$info, $header,
            ...array_slice($rows, $index * $size, $size)]],
        3 => ['История · снимки за сеанс'=>array_slice($data['history'], 0, $h-5)],
        default => ['Состояние'=>[$data['status'], ...$data['load']],
                    'Соединения'=>$data['net'], 'История'=>[$data['history'][0]]],
    };
    return $ui->render($title, [], $sections, $footer, $w, $h);
}

$terminal = new Terminal();
$ui = new Dashboard();
$recent = [];
$previousProcesses = [];
$tab = 1;
$cpuSort = false;
$page = $next = $last = $resize = 0;
$stop = false;
pcntl_async_signals(true);
foreach ([SIGINT, SIGTERM, SIGHUP] as $signal) {
    pcntl_signal($signal, static function () use (&$stop) { $stop = true; });
}
$code = 0;
try {
    if (!$once) {
        $terminal->open();
    }
    $dirty = true;
    while (!$stop) {
        $now = hrtime(true);
        $keys = $once ? '' : strtolower($terminal->readInput());
        if (str_contains($keys, 'q')) {
            break;
        }
        foreach (str_split($keys) as $key) {
            if (in_array($key, ['1','2','3'], true)) {
                $tab = (int)$key;
                $page = 0;
                $dirty = true;
            } elseif ($key === 's' && $tab === 2) {
                $cpuSort = !$cpuSort;
                $page = 0;
                $dirty = true;
            } elseif ($key === 'n' && $tab === 2) {
                $page++;
                $dirty = true;
            } elseif ($key === 'r') {
                $next = min($next, $last + 1_000_000_000);
            }
        }
        if ($now >= $next) {
            // Ошибки структуры ответа никогда не выводят данные демона в терминал.
            set_error_handler(static function () { if (error_reporting() & E_WARNING) { throw new Incompatible(); } return true; }, E_WARNING);
            try {
                $data = snapshot($path, $recent, $previousProcesses);
            } catch (Offline) {
                $previousProcesses = [];
                $data = ['error'=>'Сокет недоступен или истекло время ожидания'];
            } catch (Incompatible|JsonException|TypeError) {
                $previousProcesses = [];
                $data = ['error'=>'Несовместимый ответ демона'];
            } finally {
                restore_error_handler();
            }
            $last = hrtime(true);
            $next = $last + 3_000_000_000;
            $dirty = true;
        }
        if ($once) {
            foreach ([1,2,3] as $view) {
                foreach (screen($ui, $data, $view, 0, false, 100, 24) as $line) {
                    echo rtrim(localzet\Console\Tui\Utf8::clean($line)).PHP_EOL;
                }
                if (isset($data['error'])) {
                    $code = 1;
                    break;
                }
            }
            break;
        }
        if ($now >= $resize) {
            $before = $terminal->size();
            $dirty = $terminal->resize() !== $before || $dirty;
            $resize = $now + 1_000_000_000;
        }
        if ($dirty) {
            $terminal->draw(screen($ui, $data, $tab, $page, $cpuSort, ...$terminal->size()));
            $dirty = false;
        }
        usleep(50000);
    }
} catch (Throwable) {
    fwrite(STDERR, "Не удалось открыть или обновить терминал.\n");
    $code = 2;
} finally {
    $terminal->close();
}
exit($code);
