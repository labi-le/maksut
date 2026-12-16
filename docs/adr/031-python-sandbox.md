# 2026-12-15 — одноразовая песочница Python через gVisor `runsc`

## Context

Нужен инструмент `python` для расчётов, парсинга и коротких проверок кода
участников чата. Модель и содержимое чата недоверенные, а `ToolVisibility::All`
делает инструмент доступным каждому участнику каждой включённой группы.
Прежняя схема с постоянной Firecracker VM, bwrap внутри гостя и возвратом VM в
пул отменена: зачистка между чатами сложна, а общее гостевое ядро допускает
переход между сессиями. В v1 нет Firecracker, Kata, libkrun и WASI.

## Decision

- **Один вызов — один новый контейнер.** Host-супервизор
  (`tools/python_sandbox_supervisor.py`) на каждый запрос запускает
  `docker run --runtime=runsc --pull=never --label=maksut.python_sandbox=1
  --log-driver=none --network=none --read-only --cap-drop=ALL
  --security-opt=no-new-privileges --user=65534:65534 --cpus=1 --memory=512m
  --memory-swap=512m --pids-limit=64 --tmpfs=/tmp:rw,noexec,nosuid,nodev,size=64m,mode=1777`
  (без `--rm`, чтобы контейнер дожил до проверки своего `State`)
  из одного pinned Python-образа (`packaging/python-sandbox.Dockerfile`,
  CPython 3.12 + numpy/pandas/sympy). Код передаётся на stdin в
  `python3 -I -B -`; host-файл для кода не создаётся. Ни host mounts, ни env
  бота, ни сеть, ни persistent workspace, ни `/dev/kvm` контейнер не получает.
- **Bot не видит Docker.** Контейнер `maksut` монтирует только каталог
  `/run/maksut-python-sandbox` с сокетом супервизора (`compose.yaml`), без
  Docker socket и `/dev/kvm`. Один NDJSON-запрос на соединение:
  `{version, request_id, chat_id, user_id, code}`; `chat_id`/`user_id` берутся
  из `ToolContext`, а не из аргументов модели. Ответ содержит только
  `{version, request_id, category, exit_code, stdout, stderr, truncated}`.
  Сырые ошибки runtime, argv и хостовые пути не возвращаются.
- **Жёсткие границы.** Код ≤ 32 KiB, wall deadline 10 с (включая запуск,
  исполнение, сток вывода и cleanup), общий вывод stdout+stderr ≤ 32 KiB,
  глобальных слотов 2, 1 вызов на ответ, cooldown на пользователя и чат.
  Источник и вывод не попадают в логи (аргументы `python` не пишутся даже на
  trace).
- **Cleanup и здоровье.** После выхода основного процесса, а также до
  удаления по дедлайну (`timeout`) или лимиту вывода (`output_limit`),
  супервизор читает `docker inspect --format '{{json .State}}' <name>` и
  классифицирует результат только по состоянию контейнера: отсутствие
  контейнера, непустой `State.Error`, недопустимый `State.Status` или пустой
  `StartedAt` означают `startup_failed` с закрытием backend. Для обычного
  выхода допустим только `Status == "exited"`; для дедлайна/лимита вывода —
  `running` или `exited`, поэтому зависший до создания или старта `docker run`
  (например, pull или запуск `runsc`) также даёт `startup_failed` и
  `unhealthy`. Для обычного выхода `OOMKilled` даёт `memory_limit`; иначе
  `ExitCode` и bounded stdout/stderr дают `ok` или `nonzero_exit`. Stderr
  контейнера и exit code процесса `docker run` не участвуют в классификации,
  поэтому код участника не может напечатать маркер Docker и выйти с 125,
  чтобы закрыть инструмент, а сырые ошибки Docker CLI не попадают в ответ.
  После выхода, дедлайна или лимита вывода супервизор выполняет
  `docker rm -f <name>` и подтверждает удаление `docker inspect`
  (только «no such object» считается подтверждением). Потоки чтения
  stdout/stderr останавливаются и присоединяются до закрытия pipe-дескрипторов,
  чтобы фоновый процесс-наследник, держащий pipe, не мог привести к чтению из
  переиспользованного fd. Слот
  освобождается только после подтверждения; при неподтверждённой зачистке
  контейнер остаётся в `orphans`, backend помечается `unhealthy`, новые вызовы
  отвечают `unhealthy`, пока recovery-проба не удалит orphan и не проверит
  `docker info` (наличие runtime `runsc`) и `docker image inspect` с проверкой,
  что локальный образ всё ещё разрешается в сконфигурированный digest. При
  failed probe или `startup_failed` инструмент закрыт. `start()` и фоновый
  reaper (каждые `reaper_interval_secs`, default 5 с) находят по имени
  `maksut-python-*` (новые контейнеры также несут метку `maksut.python_sandbox=1`)
  все контейнеры, не входящие в
  `active`, удаляют их с тем же подтверждением `docker inspect` и повторяют
  recovery без нового запроса; recover сам вызывает sweep и не открывает backend,
  пока список stale-контейнеров не получен, все они не подтверждённо удалены и
  probe не прошёл; список ограничен `MAX_SWEEP_CONTAINERS` (32), и превышение
  лимита возвращает ошибку (`None`), а не усечённый успешный список, поэтому
  backend остаётся `unhealthy`; так контейнер с бесконечным циклом не переживает
  падение/перезапуск супервизора. Fallback на runc, bwrap или host Python
  отсутствует.
- **Tool contract.** `ToolKind::Python` (`python`, `ToolVisibility::All`),
  схема только `{code}` (`additionalProperties: false`), без image, runtime,
  timeout, env, mount или command. Гейт `python_sandbox.enabled` по умолчанию
  `false`; при нём инструмент не попадает в payload модели и системные
  списки. `allowed_in_research` возвращает `false`, а после `web_search`,
  `research`, `read_url`, `github_issue`/`github_search`, `chat_search`,
  `send_chat_media` или `transcribe_image` выставляется
  `ToolState.untrusted_sources`: инструмент не
  попадает в payload и отклоняется диспетчером до нового пользовательского
  запроса.
  stdout/stderr возвращаются как bounded untrusted data. Текст «You have no
  direct shell access» остаётся верным: shell хоста и отдельного shell-инструмента
  нет; код внутри песочницы по природе arbitrary native code может вызывать
  `subprocess`/`fork`, но процессы остаются внутри одноразового контейнера.
- **Quotas.** `chat.python_calls_per_reply` (default 1),
  `python_sandbox.user_cooldown_secs` (30), `chat_cooldown_secs` (10),
  `max_rate_entries` (2048) с вытеснением самой старой записи. Глобальные слоты
  и wall deadline принадлежат супервизору, не модели.
- **Ошибки.** Статические категории: `ok`, `nonzero_exit`, `timeout`,
  `memory_limit` (`State.OOMKilled`), `output_limit`,
  `startup_failed`, `unhealthy`, `rate_limited`. Таймаут и отказ cleanup не
  маскируются пустым результатом; ненулевой exit возвращает bounded вывод.

## Packaging

- `packaging/python-sandbox.nix` объявляет `pkgs.gvisor`, регистрирует
  `runsc` в `virtualisation.docker.daemon.settings.runtimes` и systemd-юнит
  `maksut-python-sandbox`; `packaging/maksut-python-sandbox.service` — тот же
  юнит вне NixOS. NixOS-модуль требует `services.maksut-python-sandbox.image`,
  а внешний юнит читает `MAKSUT_SANDBOX_IMAGE` из
  `/etc/maksut-python-sandbox/image.env`; оба обязаны передать digest, а не
  тег. Супервизор отклоняет mutable-теги в `--image`, принимает
  `sha256:<id>` (локальная сборка) или `name@sha256:<digest>` (registry) и
  проверяет в probe, что `docker image inspect` возвращает именно этот
  `Id`/`RepoDigests`; `docker run` получает `--pull=never`, поэтому
  отсутствующий или перетегированный образ не подменяется и не тянется из
  registry. Оба юнита задают `RuntimeDirectoryPreserve=yes`, чтобы
  перезапуск супервизора не пересоздавал каталог с новым inode и bind-mount в
  `compose.yaml` продолжал видеть новый `sandbox.sock`. Сокет имеет режим
  `0666` внутри каталога `0755`: API строгий, ограниченный и не содержит
  секретов, а контейнер бота работает под uid 1000.
- `packaging/python-sandbox.Dockerfile` собирает pinned Python-образ:
  базовый `python:3.12-slim-bookworm` закреплён digest
  `sha256:44cf1793efa7c7a476bb0f2cff81443f4a072c90c1cb127e2924933daa3e8c64`,
  версии numpy/pandas/sympy закреплены. После сборки immutable image ID
  (`docker image inspect --format '{{.Id}}'`) либо digest из registry
  передаётся в `--image`/`services.maksut-python-sandbox.image`/
  `/etc/maksut-python-sandbox/image.env`; mutable build-тег супервизор
  отклоняет и никогда не тянет образ (`--pull=never`).
- В `docs/guides/security.md` граница описана отдельным пунктом; в
  `docs/guides/chat.md` — строка инструмента; в `docs/guides/layout.md` —
  модули и сервис.

## Consequences

- Пул прогретых контейнеров и snapshot restore в v1 не используются: каждый
  вызов платит холодный старт runsc-контейнера, зато не существует dirty
  instance. Оптимизация допустима только без возврата выполненного контейнера в
  пул; latency измеряется тестом `tools/test_python_sandbox_hostile.py`
  (benchmark) на хосте с `MAKSUT_SANDBOX_RUNSC=1`.
- Host обязан иметь работающий Docker с runtime `runsc` и собранный образ.
  Пока их нет, `probe` возвращает `false` и инструмент отвечает `unhealthy`;
  config по умолчанию выключен.
- Тесты на реальном `runsc` (network/fs/secrets/fork bomb/timeout/output flood/
  tmpfs fill/isolation) лежат в `tools/test_python_sandbox_hostile.py` и
  запускаются только с `MAKSUT_SANDBOX_RUNSC=1` при остановленном
  `maksut-python-sandbox.service`: живой reaper удаляет неотслеживаемые
  контейнеры hostile-тестов и искажает результаты. После прогона сервис нужно
  запустить снова; lifecycle и протокол покрыты
  `tools/test_python_sandbox_supervisor.py` на fake docker.
