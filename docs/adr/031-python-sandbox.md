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
  CPython 3.12 + numpy/pandas/sympy). По умолчанию сеть остаётся
  `--network=none`; при включённом public egress вместо неё передаются только
  выделенная сеть и read-only bind-mount supervisor-owned
  `/run/maksut-python-sandbox/resolv.conf` на `/etc/resolv.conf` (см. ниже).
  Код передаётся на stdin в `python3 -I -B -`; host-файл для кода не
  создаётся. Единственный host mount — этот supervisor-owned `resolv.conf`
  (root, 0444, bounded atomic content, только для public calls); других host
  mounts, env бота, дополнительных сетей, persistent workspace или `/dev/kvm`
  контейнер не получает.
- **Public-only TCP/UDP egress — opt-in.** В `config.toml` добавлен
  `python_sandbox.public_egress` (default `false`), а супервизор включает
  политику только своим `--public-egress`/`MAKSUT_SANDBOX_PUBLIC_EGRESS`
  (default `false`) и запросом с доверенным флагом из конфигурации бота. При
  `false` супервизор не вызывает `docker network` и `nft`,
  контейнеры работают с `--network=none`, ничего не меняется. При `true` до
  перехода в `healthy=True` (и при recovery) супервизор создаёт/проверяет
  выделенную user-defined bridge-сеть `maksut-python-egress` с фиксированной
  конфликт-проверяемой подсетью `172.31.254.0/24` (проверяются все Docker-сети
  и таблица маршрутов хоста), шлюзом `172.31.254.1`,
  интерфейсом `maksut-pyegr`, `enable_icc=false` и меткой
  `maksut.python_sandbox.egress=1`. Другие Docker-сети не изменяются; любое
  пересечение подсети или имени интерфейса, чужая/изменённая сеть с тем же
  именем, недоступный inspect или ошибка create дают `healthy=False` и отказ
  Python без fallback. Firewall строится как собственная `inet` nftables
  таблица `maksut_python_sandbox` с base chains `forward` и `input`
  (priority 0, policy accept), каждая правила которой матчится только по
  `iifname "maksut-pyegr"`: чужие `FORWARD`/`INPUT`/`DOCKER-USER` и
  mailcow/native-nft правила не читаются и не меняются. В `forward` идут
  DROP для `0.0.0.0/8`, `10.0.0.0/8`, `100.64.0.0/10`, `127.0.0.0/8`,
  `169.254.0.0/16`, `172.16.0.0/12`, `192.0.0.0/24`, `192.0.2.0/24`,
  `192.88.99.0/24`, `192.168.0.0/16`, `198.18.0.0/15`, `198.51.100.0/24`,
  `203.0.113.0/24`, `224.0.0.0/4`, `240.0.0.0/4`; DROP для подсетей и
  bridge-интерфейсов всех остальных Docker-сетей (включая globally routable
  подсети) и внешних публичных IPv4 хоста из bounded `host_public_ips`/
  `--host-public-ip`/`MAKSUT_SANDBOX_HOST_PUBLIC_IPS`/Nix `hostPublicIPs`.
  Список обязан быть явно non-empty при `public_egress=true` (иначе
  config/startup отклоняется; NixOS default — `[]`, production задаёт
  `93.100.194.40` явно в host config). Discovery локальных публичных адресов —
  только additive convenience: upstream-NAT адрес `93.100.194.40` локально не
  виден и сам по себе boundary не выполняет;
  единственное исключение — DNS UDP/TCP destination port 53 к роутеру
  `192.168.1.1` (правило accept стоит до общего DROP для `192.168.0.0/16`;
  любой другой порт `192.168.1.1` и любой другой порт 53 DROP), затем TCP/UDP
  к оставшимся публичным IPv4 и финальный DROP. ICMP и прочие протоколы не
  разрешены; IPv6 целиком попадает под финальный DROP. В `input` единственное
  правило DROP для `iifname "maksut-pyegr"`, поэтому host private/public
  адреса, шлюз, опубликованные порты (включая DNAT/hairpin) и внутренние
  контейнеры недоступны. Docker embedded resolver `127.0.0.11` под runsc не
  используется: до `healthy=True` (и при recovery) супервизор атомарно
  создаёт/проверяет bounded `/run/maksut-python-sandbox/resolv.conf` (root,
  0444, содержимое только `nameserver 192.168.1.1` и bounded
  `options edns0 trust-ad`, без `search`) и монтирует его read-only в
  `/etc/resolv.conf` только в public-вызовах; ошибка создания/проверки/дрейф
  дают `healthy=False` и отказ Python. Решение принимается по destination IP,
  поэтому DNS rebinding и `mail.labile.cc -> 192.168.1.2` не дают соединения
  (разрешение имени работает через `192.168.1.1:53`, подключение к
  `192.168.1.2` — нет). Вся таблица целиком
  применяется одной bounded транзакцией `nft -f -` (create без delete, либо
  `delete table` + полная таблица в одном batch), без промежуточной
  unguarded chain; проверка идёт через bounded `nft --json list table inet
  maksut_python_sandbox` со строгим semantic compare expression/chain/rule.
  Снимок Docker-сетей пересчитывается перед каждым public-вызовом и в reaper:
  появление/изменение посторонней сети (включая публичную подсеть) не проходит
  verify и даёт `unhealthy` до пересборки. Все ensure/recovery-мутации таблицы
  и сети сериализованы общим `EGRESS_MUTATION_LOCK`, malformed JSON и ошибки
  nft/networks fail-closed, супервизор идемпотентен при рестарте (без
  дублирования правил и без потери bind-mount сокета).
- **Bot не видит Docker.** Контейнер `maksut` монтирует только каталог
  `/run/maksut-python-sandbox` с сокетом супервизора (`compose.yaml`), без
  Docker socket и `/dev/kvm`. Один NDJSON-запрос на соединение:
  `{version, request_id, chat_id, user_id, code}` с необязательным trusted
  `public_egress` bool, скопированным из конфига бота; `chat_id`/`user_id` берутся
  из `ToolContext`, а не из аргументов модели. Ответ содержит только
  `{version, request_id, category, exit_code, stdout, stderr, truncated}`.
  Сырые ошибки runtime, argv и хостовые пути не возвращаются.
- **Жёсткие границы.** Код ≤ 32 KiB, wall deadline 10 с (включая ожидание
  lock, network/nft preflight, запуск, исполнение, сток вывода и cleanup),
  общий вывод stdout+stderr ≤ 32 KiB, глобальных слотов 2, до 32 вызовов на
  ответ, cooldown на пользователя и чат только на первом Python-вызове одного
  turn. Слот проверяется до public preflight, сам preflight не держит
  `slot_lock` через await, после него слот резервируется повторной проверкой;
  старые Python tool calls/results в provider messages детерминированно
  компактифицируются при превышении cumulative cap
  `PYTHON_TOOL_CONTEXT_CAP_BYTES` (128 KiB), сохраняя число 32 executions и
  финальный synthesis. Источник и вывод не попадают в логи (аргументы
  `python` не пишутся даже на trace).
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
  recovery без нового запроса; `start()` и `recover()` сначала пытаются
  установить guard/firewall с зарезервированной половиной общего deadline под
  cleanup, затем независимо от результата guard удаляют tracked orphans и
  sweep stale по оставшемуся deadline, и только при успехе guard и sweep
  запускают отдельный runtime probe; `healthy=True` требует всех трёх условий.
  `recover()` получает один deadline с начала и передаёт остаток во все шаги
  без повторного ensure; ensure/verify egress вычисляют absolute deadline до
  ожидания `EGRESS_MUTATION_LOCK`, проверяют remaining после acquire и
  передают его дальше в Docker/nft шаги.
  Recovery не открывает backend,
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
  списки. `allowed_in_research` возвращает `false`, поэтому после успешного
  `research` инструмент скрыт из payload и отклоняется диспетчером до нового
  пользовательского запроса (post-research gate, ADR 016). После `web_search`,
  `read_url`, `github_issue`/`github_search`, `chat_search`, `send_chat_media` и
  `transcribe_image` отдельного запрета на `python` в том же ходу нет:
  `ToolState.untrusted_sources` удалён, потому что граница изоляции для кода —
  одноразовый `runsc`-контейнер, а не история чтения; результаты этих
  инструментов остаются untrusted data в контексте. stdout/stderr возвращаются
  как bounded untrusted data и не меняют доступность `python` (owner-selected
  `chain32` tradeoff). Текст «You have no direct shell access» остаётся верным:
  shell хоста и отдельного shell-инструмента нет; код внутри песочницы по
  природе arbitrary native code может вызывать `subprocess`/`fork`, но процессы
  остаются внутри одноразового контейнера.
- **Quotas.** `chat.python_calls_per_reply` (default 32) применяется ко всем,
  включая владельца; 33-й вызов отклоняется. Cooldown проверяется только на
  первом Python-вызове одного chat turn, иначе лимит 32 фиктивен. Владелец
  (`ctx.owner`, не аргумент модели) освобождён только от
  `python_sandbox.user_cooldown_secs` (15) и `chat_cooldown_secs` (5) с
  `max_rate_entries` (2048) и вытеснением самой старой записи; второй
  authorization gate не создаётся. Python-only turn получает до 32 Python-раундов
  плюс отдельный финальный synthesis; первый non-Python tool отключает
  расширенный budget, mixed/non-Python turn остаётся на `chat.tool_rounds` (default 128).
  Глобальные слоты 2, wall deadline 10 с, лимиты кода/вывода, CPU/RAM/PID/tmpfs
  и подтверждённая зачистка остаются для всех, включая владельца, потому что
  это защита хоста, а не пользовательская квота.
- **Ошибки.** Статические категории: `ok`, `nonzero_exit`, `timeout`,
  `memory_limit` (`State.OOMKilled`), `output_limit`,
  `startup_failed`, `unhealthy`, `rate_limited`. Таймаут и отказ cleanup не
  маскируются пустым результатом; ненулевой exit возвращает bounded вывод.
- **Проверки.** Детерминированные политики и setup проверяются
  `tools/test_python_sandbox_network.py` и fake-docker/fake-nft тестами
  `tools/test_python_sandbox_supervisor.py` (default-off без network/nft,
  argv сети/mount, fail-closed конфликт/ошибки, malformed JSON, drift,
  атомарный create/replace одним `nft -f`, идемпотентный restart; fake-docker
  harness изолирует host route/local-public-IP detection); проверки
  `resolv.conf` лежат в `tools/test_python_sandbox_resolv.py` (bounded atomic
  create/verify, 0444, symlink/oversize/ошибка fail-closed). Реальная матрица
  на `runsc` и production firewall лежит в
  `tools/test_python_sandbox_hostile.py` за
  `MAKSUT_SANDBOX_RUNSC=1` и `MAKSUT_SANDBOX_PUBLIC_EGRESS=1`: публичные TCP
  connect/HTTPS/UDP DNS к `192.168.1.1`, запрет loopback/RFC1918/CGNAT/
  link-local/benchmark/multicast/reserved, gateway/host IPs, других портов
  роутера, `mail.labile.cc` и других container networks; default-off
  по-прежнему проверяет `--network=none`; public call несёт только один
  read-only `resolv.conf` bind mount, без других mounts; `resolv.conf` внутри
  содержит только `192.168.1.1` и bounded options. Negative suite
  доказывает listening-host listener, labeled container-listener в отдельной
  Docker-сети и реальный listening HTTPS на public IP хоста (`93.100.194.40`)
  снаружи песочницы, затем требует отказа из песочницы; fake-docker тесты
  дополнительно проверяют атомарный create/replace одним `nft -f`,
  malformed JSON, конкурентные recovery, внешний public-IP drop и появление
  Docker-сети с globally routable подсетью до allow; fake-supervisor тесты
  также проверяют slot/busy до preflight, отсутствие `slot_lock` через await,
  единый deadline lock wait/preflight/execution, порядок startup/recovery и
  один ensure в recover. Rust-тесты
  доказывают 32 последовательных Python-вызова + финальный synthesis, отказ
  33-го для owner и обычного участника, cooldown только на первом вызове turn,
  неизменный mixed budget, отсутствие taint от Python stdout/stderr и
  cumulative cap компактификации старых Python calls/results при 32 больших
  выводах.

## Packaging

- `packaging/python-sandbox.nix` объявляет `pkgs.gvisor`, регистрирует
  `runsc` в `virtualisation.docker.daemon.settings.runtimes` и systemd-юнит
  `maksut-python-sandbox`; `packaging/maksut-python-sandbox.service` — тот же
  юнит вне NixOS. Включение egress требует `public_egress = true` в
  `[python_sandbox]` конфига бота и `--public-egress` (или
  `MAKSUT_SANDBOX_PUBLIC_EGRESS=true` / NixOS
  `services.maksut-python-sandbox.publicEgress = true`) на хосте; путь к
  `nft` задаёт `--nft-bin` (в NixOS/service — explicit
  `${pkgs.nftables}/bin/nft`); внешние
  публичные адреса хоста задаёт `host_public_ips`/`--host-public-ip`/
  `MAKSUT_SANDBOX_HOST_PUBLIC_IPS` или `services.maksut-python-sandbox.hostPublicIPs`;
  при `public_egress=true` список обязан быть явно non-empty (иначе
  config/startup отклоняется), NixOS default — `[]`, production явно задаёт
  `93.100.194.40` в host config. NixOS-модуль
  требует `services.maksut-python-sandbox.image`,
  а внешний юнит читает `MAKSUT_SANDBOX_IMAGE` из
  `/etc/maksut-python-sandbox/image.env`; оба обязаны передать digest, а не
  тег. Супервизор отклоняет mutable-теги в `--image`, принимает
  `sha256:<id>` (локальная сборка) или `name@sha256:<digest>` (registry) и
  проверяет в probe, что `docker image inspect` возвращает именно этот
  `Id`/`RepoDigests`; `docker run` получает `--pull=never`, поэтому
  отсутствующий или перетегированный образ не подменяется и не тянется из
  registry. Оба юнита задают `RuntimeDirectoryPreserve=yes`, чтобы
  перезапуск супервизора не пересоздавал каталог с новым inode и bind-mount в
  `compose.yaml` продолжал видеть новый `sandbox.sock`. Тот же
  `RuntimeDirectory` хранит supervisor-owned `resolv.conf` (root, 0444,
  атомарно пересоздаётся/проверяется перед healthy), который монтируется
  только в `/etc/resolv.conf` public-вызовов; других host mounts нет. Сокет
  имеет режим `0666` внутри каталога `0755`: API строгий, ограниченный и не
  содержит секретов, а контейнер бота работает под uid 1000.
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
