# Максут

Telegram-бот на Rust (`maksut`) для скачивания медиа по ссылкам YouTube, Pinterest, X/Twitter, Instagram и TikTok, свободного общения в чате и самоулучшения через изолированный пайплайн.

Что изменилось в поведении бота — в [`CHANGELOG.md`](./CHANGELOG.md).

Архитектура, ограничения и детали реализации вынесены в [`AGENTS.md`](./AGENTS.md) и тематические гайды в [`docs/guides/`](./docs/guides/):

- [`docs/guides/layout.md`](./docs/guides/layout.md): карта модулей `src/` и Python-сервисов `tools/`
- [`docs/guides/media.md`](./docs/guides/media.md): загрузка видео и фото, проверка аудио, конвертация в MP4, альбомы, подписи, 24-часовой кэш `file_id` и категории ошибок
- [`docs/guides/chat.md`](./docs/guides/chat.md): свободное общение с LLM, память чата, стикеры, `web_search`, `research`, `read_url` и реестр инструментов
- [`docs/guides/self-improve.md`](./docs/guides/self-improve.md): двухэтапный пайплайн самоулучшения (`plan` -> `deploy`) и контракт `tools/omp_worker.py`
- [`docs/guides/cookies.md`](./docs/guides/cookies.md): экспорт cookies Chrome по SSH и сервис `cookie-refresh`
- [`docs/guides/security.md`](./docs/guides/security.md): SSRF-фильтры, границы прав инструментов, защита от промпт-инъекций и изоляция контейнеров
- [`docs/guides/workflow.md`](./docs/guides/workflow.md): обязательный цикл разработки и ревью

## Запуск и обслуживание

Бот работает через исходящие соединения, без `host network` и внешней СУБД. Единственный опубликованный порт — `127.0.0.1:8090` для веб-настроек, и он слушает только после `[web] enabled = true`; до контейнера его достигает лишь хостовый reverse proxy. Для первого запуска создайте `.env` из `.env.example` (`chmod 600 .env`), задайте `BOT_TOKEN` и `OWNER_ID`, настройте SSH-ключ `cookie-refresh` по [`docs/guides/cookies.md`](./docs/guides/cookies.md) и создайте каталог `self-improve/`:

```sh
mkdir -p self-improve
docker compose -f compose.yaml up --build -d --remove-orphans
docker compose -f compose.yaml logs -f maksut
```

При запуске вне Compose endpoint и модель также настраиваются через `voice.base_url` и `voice.model` в `config.toml`.

Обновление и остановка (при пуше в `main` GitHub Actions сам публикует образ `ghcr.io/labi-le/maksut:<sha>`; сделайте пакет `maksut` публичным в настройках GitHub Packages или выполните один раз `gh auth token | docker login ghcr.io -u labi-le --password-stdin` на хосте, после чего вебхук publish-image (`tools/deploy_hook.py`) сам делает `docker pull` и `docker compose up -d --no-build --remove-orphans maksut qdrant embeddings` по `origin/main`, таймера-страховки нет: пропущенную доставку восстанавливают кнопкой *Redeliver* в GitHub или `make deploy-now` (образ, `compose.yaml` и исходники для `inspect_code` берутся из одного коммита, незакоммиченные правки чекаута деплой не блокируют и в контейнер не попадают, а тик с уже совпадающим `deployed_sha` всё равно сверяет образ и `MAKSUT_CODE_DIR` запущенного контейнера с этим sha и пересоздаёт контейнер при расхождении — это видно в `make deploy-status` строкой `drift`; [ADR 023](docs/adr/023-auto-deploy-from-remote.md)); не используйте `docker compose down -v`, чтобы не удалить volume `maksut_data` с SQLite-базой):

```sh
docker compose -f compose.yaml pull maksut && docker compose -f compose.yaml up -d --no-build --remove-orphans maksut
docker compose -f compose.yaml down
```

Для смены `BOT_TOKEN`, `OWNER_ID` или путей в `.env` пересоздайте контейнер через `docker compose -f compose.yaml up -d --force-recreate` (`env_file` читает переменные из `.env`, экспортированные в оболочке значения их не переопределяют). Обычное обновление `cookies.txt` перезапуска не требует.

### Конфигурация

Настройки читаются из `config.toml` в рабочем каталоге процесса (в образе это `/data`, поэтому файл кладётся в volume как `/data/config.toml`), другой путь задаёт `MAKSUT_CONFIG`; явно заданный, но отсутствующий путь считается ошибкой запуска. Шаблон со всеми секциями и значениями по умолчанию лежит в [`example.config.toml`](./example.config.toml). Приоритет: встроенные значения < файл < переменные окружения, поэтому переменные (`DATABASE_URL`, `DOWNLOAD_DIR`, `LLM_*` и остальные) по-прежнему переопределяют файл. Секреты (`BOT_TOKEN`, `OWNER_ID`, `LLM_API_KEY`, `TAVILY_API_KEY`) задаются только через окружение. Неизвестный ключ или значение вне допустимого диапазона останавливает запуск с сообщением об этом ключе. Уровень логов задаётся ключом `log.level`, строка лога несёт модуль и файл:строку, а `#[instrument]`-спаны добавляют имя функции.

### Голосовые сообщения

Голосовые и аудиовложения бот отправляет в GigaAM v4 на сервере через LiteLLM `https://llm.labile.cc/v1` (`model=stt`), используя тот же `LLM_API_KEY`, что и для основной модели. Лимит `voice.max_bytes` по умолчанию 960 KiB, чтобы multipart-запрос укладывался в лимит шлюза 1 MiB; при поднятом лимите файлы около 1 MiB и выше могут получить HTTP 413. На HTTP 400 бот конвертирует исходное аудио в WAV 16 кГц моно через ffmpeg и разбивает его на сегменты не больше `voice.max_bytes` (в пределах таймаута голосовой расшифровки); сегменты отправляются по очереди, а их расшифровки склеиваются через пробел. WAV 16 кГц моно занимает 32 000 байт/с, поэтому при лимите по умолчанию 960 KiB один сегмент вмещает около 30 с; более длинные файлы делятся на несколько сегментов. Сегментированный ретрай снимает ограничение одного запроса для аудио, которое укладывается в `voice.max_duration_secs`, `voice.max_bytes` (этот лимит ограничивает и скачиваемый исходный файл) и таймаут расшифровки. Если реальная длительность существенно превышает заявленную в метаданных и конвертация упирается в свой предел, частичная расшифровка не отправляется: голосовое получает обычный маркер ошибки распознавания.

Старый volume `maksut_speaches` больше не используется; он остаётся на диске и не удаляется автоматически.

### Веб-настройки

`/settings` в личном чате (только `OWNER_ID`) отвечает кнопкой, открывающей страницу настроек в браузере по `web.public_url`. При первом входе страница просит задать пароль: он хранится в SQLite как Argon2id-хэш, а не в конфиге или окружении. В приложении пять вкладок: «Память», «Настройки», «Чаты», «Задачи» и «Доступ». «Память» показывает и правит все строки `bot_self_memory` — включая директивы владельца (`source_url` пуст, бейдж `[owner]`) — и память выбранного чата: сводку и историю сообщений с курсорной подгрузкой по 100 сообщений на страницу. «Настройки» — дерево всех листовых ключей `config.toml` (23 секции) с типами, default, поиском, фильтром изменённых, сбросом к default и плашкой «после рестарта»; секреты замаскированы, ключи, перекрытые переменной окружения, только для чтения. «Чаты» — список всех известных чатов с названиями (или `чат <id>`), счётчиками и экраном выбранного чата: сводка, последние сообщения, «забыть» сообщение, включение группы и `router_mode`/`router_min_confidence`. Правки памяти и сообщений идут через `self_memory` и `chat_admin`, SQL из веб-слоя не пишется.

Включение в `/data/config.toml`:

```toml
[web]
enabled = true
listen = "0.0.0.0:8090"
public_url = "https://maksut.example.org/"
```

Контейнер слушает все интерфейсы своей bridge-сети, а `compose.yaml` публикует только петлю (`127.0.0.1:8090`), поэтому снаружи есть один путь — хостовый nginx, который завершает TLS:

```nginx
server {
    listen 443 ssl;
    server_name maksut.example.org;
    # ssl_certificate ...;
    location / {
        proxy_pass http://127.0.0.1:8090;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }
}
```

Авторизация — пароль входа. Успешный вход ставит HttpOnly-cookie `maksut_web` (`Path=/`, `SameSite=Strict`, `Secure` при https-адресе, срок `web.auth_max_age_secs`), а сервер хранит только `sha256` токена в таблице `web_sessions` с `expires_at` и удаляет просроченные строки при обращении. Статика публична, потому что страница грузится до входа; все `/api/*`, кроме `/api/auth*`, закрыты сессией.

Лимит неудачных входов — 5 попыток на клиента за 10 минут; клиент берётся из `X-Real-IP`, который nginx обязан перезаписывать (`proxy_set_header X-Real-IP $remote_addr;`), иначе все проксированные клиенты делят один бакет. Глобального счётчика нет намеренно: потолок на инстанс позволял бы заблокировать единственного владельца; при желании добавьте на краю `limit_req` для `/api/auth/login`. Пока пароль не задан, страница открыта любому, кто до неё дошёл: задайте пароль сразу после включения `[web]` (или не публикуйте страницу до этого).

Запуск хостового оркестратора самоулучшения и вебхука автодеплоя из GHCR:

```sh
cp packaging/maksut-self-improve.service packaging/maksut-deploy-hook.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now maksut-self-improve.service maksut-deploy-hook.service
make deploy-status
make logs
```

Для локальной разработки используется `shell.nix`:

```sh
CARGO_TARGET_DIR=/tmp/maksut-target nix-shell --run "cargo test"
nix-shell --run "python3 -m unittest discover -s tools -p 'test_*.py'"
```

## Сборка и проверки

Rust компилируется на `pc` через `cargo-slot`: команда занимает общий слот сборки, при необходимости переносит дерево на `pc` и держит `CARGO_TARGET_DIR` в `/home/labile/.cache/cargo-pc`. Аргументы совпадают с обычным `cargo`, тулчейн поставляет `nix-shell` (`shell.nix`):

```sh
timeout 900 cargo-slot cargo check --all-targets
timeout 900 cargo-slot cargo test
timeout 900 cargo-slot cargo clippy --all-targets
```

## Использование

- **Ссылки и группы:** в личном чате бот принимает ссылки только от владельца (`OWNER_ID`). В группах обработка по умолчанию выключена и управляется владельцем через `/maksut on`, `/maksut off` и `/maksut status` (у бота должен быть выключен Privacy Mode в BotFather и выдано право `can_delete_messages` для удаления исходной ссылки после доставки). Во включённой группе ссылки принимает от любого участника с лимитом на отправителя (`media.user_download_limit`, по умолчанию 3); остальные действия остаются owner-only.
- **Свободное общение (`LLM_API_KEY`):** в личке отвечает владельцу на любой текст без ссылки и команды; во включённой группе отвечает реплаем на `@имя_бота`, реплай на сообщение бота, обращение `максут`/`максутка`/`maksut`, а также поддерживает живой разговор в чате ещё 3 минуты (`chat.followup_window_secs`, по умолчанию 180 s) после своего ответа без повторного упоминания имени (если реплика не по теме — молчит, а при явном посыле окно закрывается сразу). Всем участникам доступны `web_search` (автоматическая цепочка провайдеров без ключей: Firecrawl, DuckDuckGo, Parallel MCP, Exa MCP, Startpage, Mojeek, Ecosia + Tavily при наличии ключа), `research` (параллельный консенсус-опрос нескольких поисковых движков без ключей, как `web/public` в omp), `research_status` (снимок активных и недавних ресерчей чата: id, какой вопрос, прогресс по запросам, сколько источников и сколько времени идёт), `research_cancel` (отмена долгого ресерча с возвратом частичного досье: свою задачу отменяет автор, любую — владелец бота), `read_url` (чтение и навигация по сайтам с селекторами строк `:1-120`, `:-80`, `:raw` и спец-ридерами для GitHub, Reddit, Wikipedia, Hacker News, crates.io, PyPI и RSS/Atom), `chat_search` (семантический и лексический поиск по истории сообщений и VLM-описаниям медиа чата в Qdrant/SQLite), `send_chat_media` (отправка найденного в истории чата фото, видео, гифки, документа, голосового или стикера по `message_id`/`storage_key` через `file_id` с откатом на Garage), `propose_feature`, `feature_status`, `inspect_code`, `find_stickers` и `send_sticker`; владельцу дополнительно доступны `feature_confirmation`, `remember_self`, `chat_index` и `chat_settings`.
Перед вызовом тяжёлой модели решение «молчать / ждать / ответить текстом / ответить стикером» может принимать роутер внимания (`[router]` в конфиге, режимы `off` и `jev`): `jev` — TypeSafe System One API (`reply` / `sticker` / `wait` / `silent`) с `JEV_API_KEY` и детерминированным откатом (`decide_rules`); прямые вопросы и длинные обращения идут сразу в `reply`, а короткие эмоциональные реплики проходят через `jev`, чтобы бот мог врезать подходящим стикером вместо длинного текста (при этом прямое обращение никогда не игнорируется, кроме стоп-фразы, которая молча закрывает окно) ([ADR 025](./docs/adr/025-chat-decision-router.md)). Режим и порог настраиваются глобально в `[router]` и переопределяются для отдельного чата: владелец пишет боту обычным текстом («включи тут роутер с порогом 0.7», «покажи настройки чата», «выруби роутер в этом чате»), и модель вызывает owner-инструмент `chat_settings` (`get` / `set` / `reset`, `chat_id` по умолчанию текущий), либо правит чаты во вкладке «Чаты» веб-настроек (`GET /api/chats`, `PUT`/`DELETE /api/chats/{chat_id}`); `router_mode` (`off`/`jev`) и `router_min_confidence` (0..1) хранятся в SQLite-таблице `chat_settings`, а глобальный конфиг остаётся фолбэком.
- **Самоулучшение:** владелец может ставить задачи через `/improve <цель>` или в диалоге (`propose_feature`), проверять очередь (`/improve status [id]`, `feature_status`, `feature_confirmation`) и управлять заявками кнопками либо командами в личке: `одобри #id`, `отклони #id`, `отмени #id`, `подними #id`, `опусти #id`, `приоритет #id <n>`, `/improve off` ([`docs/guides/self-improve.md`](./docs/guides/self-improve.md)).

## Диагностика неудачных загрузок

Безопасная трасса последних 200 ошибок загрузки хранится в таблицах `download_failures` и `download_failure_events` в `/data/maksut.db` (без query-параметров, токенов, cookies и сырого stderr):

```sh
docker compose -f compose.yaml exec -T maksut python3 -c 'import sqlite3; db=sqlite3.connect("file:/data/maksut.db?mode=ro", uri=True); print(*db.execute("SELECT f.rowid, f.created_at, f.url_host, f.url_path, e.event_index, e.stage, e.detail, e.exit_code FROM (SELECT rowid, * FROM download_failures ORDER BY rowid DESC LIMIT 30) AS f JOIN download_failure_events AS e ON e.failure_rowid = f.rowid ORDER BY f.rowid DESC, e.event_index"), sep="\n")'
```
