<p align="center"><img src="assets/dragon.svg" width="96" alt="dragon-tui"></p>

# dragon-tui

Una TUI para terminal que orquesta varios agentes de IA desde una sola pantalla.

## Qué es

dragon-tui es una interfaz de terminal escrita en Rust con [ratatui](https://ratatui.rs). Permite mantener varias conversaciones con distintos agentes de IA (cada una con su agente, modelo y directorio de trabajo), seguir en vivo lo que hace cada agente (razonamiento, llamadas a herramientas, subagentes, tokens y coste) y, cuando el directorio de trabajo tiene un flujo de features, ver ese flujo como un pipeline con un panel por rol.

Es un proyecto personal en fase alfa para Windows 11.

## Características

- Layout de tres columnas: conversaciones, chat y agentes en ejecución.
- Sesiones persistentes y reanudables, guardadas como JSONL.
- Adaptadores para Strata (local, HTTP), Claude Code, Codex, Pi y Opencode.
- Panel de agentes en vivo con estado y contadores. El coste y la caché solo se muestran cuando el CLI los informa.
- Vista de detalle de un agente: razonamiento, herramientas (bloques plegables) y árbol de subagentes.
- Bloques plegables para razonamiento, herramientas y resultados, en el chat y en el orquestador.
- Selector de preguntas cuando el agente pide una decisión (estado `ESPERANDO`).
- Barra de uso (5 h y 7 d) de Claude Code y Codex, cuando hay datos locales.
- Edición de texto con cursor completo (flechas, Inicio/Fin, borrado por palabra) y ratón (clic y rueda).
- Diálogo "Nueva conversación" para elegir agente, modelo, directorio y título.
- Pantalla de Ajustes que comprueba qué adaptadores están instalados o conectados y permite configurar el orquestador.
- Modo Enrage: pipeline de features y paneles por rol, con instancias de agente que se lanzan, interrumpen, reanudan y asignan a tarjetas del pipeline.
- Tema oscuro con acento naranja/rojo.

## Cómo funciona

### Adaptadores y eventos normalizados

Cada agente se conecta a través de un adaptador que implementa el trait `AgentAdapter` (`src/agent/adapter.rs`):

```rust
#[async_trait]
pub trait AgentAdapter: Send {
    async fn start(&mut self) -> Result<EventStream, String>;
    async fn send(&mut self, message: String) -> Result<(), String>;
    async fn stop(&mut self) -> Result<(), String>;
}
```

`start` devuelve un stream de `AgentEvent` (`src/agent/event.rs`), el formato normalizado que entiende la interfaz independientemente del CLI de origen:

- `Thinking(String)`: razonamiento del agente.
- `Text(String)`: texto de respuesta.
- `ToolCall { id, name, args }` y `ToolResult { id, output, is_error }`: uso de herramientas.
- `Usage { input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, cost_usd }`: consumo. Los tokens de entrada no incluyen la caché; la caché y el coste valen 0 o `None` cuando el CLI no los informa.
- `SubagentSpawn { id, parent_id, name }` y `SubagentEnd { id }`: creación y fin de subagentes.
- `Question { id, header, question, options, multi_select }`: pregunta estructurada con opciones (`AskUserQuestion` de Claude Code, `question` de Opencode).

Cada adaptador traduce el formato de su agente a estos eventos. La interfaz no conoce los detalles de ningún CLI.

Antigravity aún no tiene adaptador. La CLI `agy` permite consultar modelos con
`agy models`, listar conversaciones con `agy conversations list --limit 0` y
reanudar una por ID con `agy --conversation <id>`; `agy --continue` recupera la
más reciente. La salida de estos listados es texto y no se ha verificado un
formato JSON estable. Para una integración futura, `agy acp` ofrece un servidor
ACP por stdio, pero sus mensajes todavía no se han validado en este proyecto.
Consulta la [referencia oficial](https://antigravity.google/docs/cli/reference/)
y la [documentación de conversaciones](https://antigravity.google/docs/cli/conversations/).

Adaptadores incluidos (`src/agent/`):

| Agente | Adaptador | Cómo se conecta |
|---|---|---|
| Strata | `strata.rs` | HTTP a `http://127.0.0.1:8080` (endpoint de chat compatible con OpenAI). |
| Claude Code | `claude_code.rs` | Ejecuta `claude -p <mensaje> --output-format stream-json --verbose` (con `--resume` para continuar la sesión). |
| Codex | `codex.rs` | Ejecuta `codex exec --json <prompt>`; un proceso por mensaje. |
| Pi | `pi.rs` | Ejecuta `pi --mode rpc --no-session` y se comunica por stdin/stdout. |
| Opencode | `opencode.rs` | HTTP y SSE contra un servidor ya en marcha en `http://127.0.0.1:4096` (`opencode serve --port 4096 --hostname 127.0.0.1`). |

Los CLI de Claude Code, Codex y Pi se localizan en el `PATH` (`which.rs`), incluidas las extensiones `.cmd` y `.exe` de Windows.

### Hub, sesiones y persistencia

- El `Hub` (`src/live.rs`) mantiene un runtime de tokio y un adaptador por conversación. Los eventos vuelven a la interfaz por un canal síncrono, así que el bucle de la UI nunca espera a la red ni a los procesos.
- Cada conversación se guarda en `SessionStore::default_root()` (`src/session/store.rs`): `%APPDATA%\dragon-tui` en Windows (o `~/.dragon-tui` si no existe `APPDATA`). Cada sesión es un fichero `<id>.jsonl`: la primera línea es la metadata de la sesión (agente, modelo, directorio, título) y las siguientes son los `AgentEvent` en orden.
- Al arrancar se cargan las conversaciones guardadas. La primera vez que se activa una conversación en la sesión, sus eventos guardados se reproducen para reconstruir el chat y el panel de detalle.

### Paneles

La pantalla principal tiene tres columnas (`src/ui.rs`), con proporciones 22 % / 53 % / 25 %:

1. **Conversaciones**: sesiones guardadas, de la más reciente a la más antigua.
2. **Chat**: mensajes de la conversación activa y caja de entrada.
3. **Agentes**: agentes que están ejecutándose, con su estado y contadores. Un agente que espera tu respuesta aparece como `ESPERANDO`.

La barra inferior muestra las teclas disponibles en cada momento y, si cabe, la barra de uso cuando hay datos:

- **Claude Code**: lee `~/.claude/usage.json`, que escribe la captura de la statusline del skill `usage-budget` (`five_hour` / `seven_day`, con `pct` y `resets_at`).
- **Codex**: lee el último rollout de `~/.codex/sessions` (`rate_limits`: `primary` = 5 h, `secondary` = 7 d).

La lectura es local, sin red. Sin datos, no se muestra la barra.

Cuando un agente hace una pregunta estructurada, aparece un selector en el chat: `Arriba`/`Abajo` o `j`/`k` mueven, `1`-`9` eligen por número (en selección simple, eligen y confirman), `Espacio` marca opciones (solo en selección múltiple), `Enter` confirma y `Esc` cancela. La opción *Otro* permite escribir una respuesta libre (`Esc` vuelve a la lista). La respuesta se envía al agente como siguiente mensaje.

### Detalle de agente

Al abrir un agente del panel (Enter), su vista ocupa las tres columnas y muestra: cabecera (agente, modelo, estado, tokens y coste), la sección de razonamiento, la lista de herramientas (expandibles) y el árbol de subagentes. Los tokens incluyen la caché solo si hay caché; el coste aparece solo si el CLI lo informa.

### Modo Enrage

Enrage (`src/enrage.rs`) reemplaza el área principal por tres zonas: el pipeline arriba a la izquierda, el chat del orquestador debajo de él, también a la izquierda, y el visor a la derecha a toda altura.

- **Pipeline** (arriba a la izquierda): las features de un flujo de trabajo en cuatro columnas, *Refinar*, *Implementar*, *Testear* y *Desplegar*, con el estado de cada tarjeta. El código sabe asignar a cada tarjeta una etapa de Kanban, pero todavía no hay de dónde leerla: hoy la columna depende solo del estado de la feature.
- **Visor** (a la derecha, toda la altura, `src/enrage_viewer.rs`): barra de tabs donde cada tab es la sesión en vivo de un agente (detalle, transcripción y entrada de texto) o un archivo de solo lectura (números de línea, scroll, límite de 1 MB con aviso, binarios rechazados, solo rutas dentro del proyecto). El orquestador no se duplica en el visor.
- **Resumen por rol** (cabecera): una línea compacta con las instancias vivas por rol (*Refinador*, *Programador*, *Tester*, *Desplegador*); el Orquestador es único y los demás admiten varias instancias.

Enrage solo está disponible si el directorio desde el que se lanza dragon-tui contiene un flujo de features reconocible. La app lo vigila y actualiza el pipeline cuando cambia el estado. Desde Enrage se pueden crear instancias de cualquiera de los cinco agentes, escribirles, interrumpirlas, reanudarlas, cerrarlas y asignarles la tarjeta seleccionada del pipeline. La lectura del flujo es de solo lectura: la app no escribe en el proyecto.

El chat del orquestador es una conversación normal (mismo componente de chat e input que cualquier sesión) y solo muestra conversación:

- **Aislamiento (Claude Code)**: el orquestador se lanza con `--setting-sources=` (sin hooks ni ajustes del usuario), `--strict-mcp-config` (sin MCP) y `--disable-slash-commands` (sin skills), añadidos antes de los `extra_args` del usuario, que nunca se pisan. No se usa `--bare` porque rompe el login. Su directorio de trabajo es la raíz del proyecto del flujo. Con otros agentes solo cambia el directorio.
- **Filtro de visualización** (`src/chat_filter.rs`, lista de patrones en un solo sitio): oculta en el chat los `<system-reminder>`, la salida de hooks, los avisos de MCP/herramientas diferidas y los bloques `dragon`. Solo afecta a lo que se pinta; el parser de comandos sigue leyendo el texto original.
- **Resultados de comandos**: una línea corta por comando (`OK spawn programador-1`, `ERR motivo`, máx. 120 caracteres). El mensaje de vuelta al modelo es el mismo resumen compacto y no se vuelca al chat.

## Diagrama de flujo

```
  teclado / raton
        |
        v
  +-------------+   AgentEvent (via canal)   +----------------------+
  |     App     | <------------------------- |  Hub (tokio)         |
  |  (ratatui)  |                            |  un adaptador por    |
  +-------------+                            |  conversacion        |
        |   ^                                +----------+-----------+
        |   |                                           |
        |   +-- Enrage: pipeline + orquestador + visor                | AgentAdapter
        |                                               v
        v                                  Strata | Claude Code | Codex | Pi | Opencode
  %APPDATA%\dragon-tui\<id>.jsonl          (cada uno habla con su CLI o servidor)
```

## Requisitos

- **Sistema operativo**: Windows 11. Mac y Linux quedan fuera de la v1.
- **Rust**: edición 2024 (`edition = "2024"` en `Cargo.toml`), es decir, Rust 1.85 o superior.
- **Terminal** con color RGB de 24 bits.
- **CLIs de agentes (opcionales)**: solo son necesarios para los agentes que quieras usar. `claude`, `codex`, `pi` y `opencode` deben estar en el `PATH`.
- **Strata (opcional)**: servidor local escuchando en `127.0.0.1:8080`.
- **Opencode (opcional)**: `opencode serve --port 4096 --hostname 127.0.0.1` en marcha.

La pantalla de Ajustes (F2) indica qué adaptadores están disponibles.

## Instalación rápida

Para Windows 11, sin permisos de administrador:

1. Descarga el zip de la última versión desde la sección **Releases** del repositorio.
2. Descomprímelo en una carpeta.
3. Desde esa carpeta, ejecuta el instalador:

   ```powershell
   powershell -ExecutionPolicy Bypass -File install.ps1
   ```

4. Abre una terminal nueva y arranca la app desde cualquier directorio con:

   ```powershell
   dt
   ```

   `dragon-tui` también funciona. El instalador copia el ejecutable a `%LOCALAPPDATA%\dragon-tui\bin` (como `dragon-tui.exe` y `dt.exe`) y añade esa carpeta al PATH de tu usuario. Si ya existe otro comando `dt` en el PATH, el instalador no lo sobrescribe salvo que pases `-Force`.

Para desinstalar, ejecuta el mismo script con `-Uninstall`:

```powershell
powershell -ExecutionPolicy Bypass -File install.ps1 -Uninstall
```

Esto borra los dos ejecutables, quita la entrada del PATH y elimina la carpeta si queda vacía.

**Alternativas**

- Para generar el zip de release tú mismo: `powershell -ExecutionPolicy Bypass -File scripts/package.ps1` (deja `dist\dragon-tui-<versión>-windows-x64.zip` con ejecutable, instalador y README).
- Con Rust instalado, `cargo install --path .` deja `dragon-tui.exe` en `~/.cargo/bin`, que suele estar ya en el PATH.
- Si prefieres un nombre corto sin copiar el ejecutable, añade un alias en tu perfil de PowerShell (`$PROFILE`):

  ```powershell
  Set-Alias dt dragon-tui
  ```

## Compilar y ejecutar

```bash
git clone <url-del-repositorio>
cd dragon-tui
cargo run --release
```

Para compilar sin ejecutar: `cargo build --release`. El binario queda en `target\release\dragon-tui.exe`.

Ejecuta la app desde el directorio donde quieras que trabajen los agentes: el modo Enrage se activa según ese directorio.

## Variables de entorno

| Variable | Efecto |
|---|---|
| `DRAGON_ASCII=1` | Iconos en ASCII, para terminales sin los símbolos por defecto. |
| `DRAGON_EDITOR` | Comando para abrir archivos (por ejemplo `code -r`). Sin valor, se usa la asociación del sistema. |
| `DRAGON_PERMISSION_MODE` | Fuerza el modo de permisos de todos los agentes: `default`, `accept_edits`, `plan` o `yolo`. Prevalece sobre Ajustes y el orquestador. Si el agente no soporta el modo, usa `default`. |
| `DRAGON_REDUCED_MOTION=1` | Sin animación de transición al entrar o salir de Enrage. Equivale a la opción "Reducir animacion" de Ajustes, y la fuerza. |
| `DRAGON_IMAGES=1` | Muestra las miniaturas de Stitch como imagen, si el terminal lo soporta. Sin esta variable se usa el recuadro de texto. |

## Atajos de teclado

Verificados contra `src/app.rs`, `src/app/lifecycle.rs`, `src/interact.rs`, `src/dialog.rs`, `src/picker.rs`, `src/blocks.rs`, `src/panels/` y `src/settings.rs`.

### Global

| Tecla | Acción |
|---|---|
| `Ctrl+C` | Salir (siempre). |
| `q` | Salir, cuando el foco no está en el chat ni hay un diálogo o detalle abierto. En Ajustes y en Enrage (fuera de escritura) también sale. |
| `Tab` / `Shift+Tab` | Cambiar el foco entre Conversaciones, Chat y Agentes. |
| `F2` | Abrir o cerrar Ajustes. |
| `Ctrl+N` | Abrir el diálogo "Nueva conversación". |
| `Ctrl+E` | Activar o desactivar Enrage (solo si hay un flujo de features en el directorio). Al activarlo, la conversación activa se enlaza como orquestador; sin conversación activa, se crea la instancia Orquestador. |
| `E` | Igual que `Ctrl+E` cuando el foco no está en el chat. Dentro del chat, `E` escribe la letra. Con Enrage activo, `E` también lo desactiva. |

### Conversaciones (foco en la columna izquierda)

| Tecla | Acción |
|---|---|
| `Arriba` / `k` | Conversación anterior. |
| `Abajo` / `j` | Conversación siguiente. |
| `Enter` | Abrir la conversación seleccionada. |
| `x` / `Supr` | Cerrar la conversación seleccionada: para su agente y conserva el historial. Enviar un mensaje la reabre. |
| `D` | Borrar la conversación seleccionada (historial incluido), previa confirmación. |
| `Ctrl+W` | Cerrar la conversación seleccionada (o la activa), desde cualquier columna. |
| `Ctrl+D` | Borrar la conversación seleccionada (o la activa), previa confirmación. |
| Clic en el ✕ de la fila | Pide confirmación para borrar esa conversación. |

### Chat (foco en el chat)

| Tecla | Acción |
|---|---|
| Letras, números, símbolos | Escribir en la caja de entrada. |
| `Enter` | Enviar el mensaje. |
| `Shift+Enter` / `Alt+Enter` | Nueva línea en la entrada. |
| `Izquierda` / `Derecha` | Mover el cursor un carácter. |
| `Ctrl+Izquierda` / `Ctrl+Derecha` (o `Alt`) | Mover el cursor una palabra. |
| `Inicio` / `Fin` | Ir al inicio o al final de la línea. |
| `Arriba` / `Abajo` | Subir o bajar una fila de la entrada. Con la entrada vacía, mueven el foco entre bloques plegables. |
| `Backspace` | Borrar el carácter anterior. |
| `Supr` | Borrar el carácter siguiente. |
| `Ctrl+Backspace` (o `Alt`) | Borrar la palabra anterior. |
| `RePág` / `AvPág` | Desplazar el chat 5 líneas. |
| `/` | Abre el selector de skills al empezar la entrada o tras un espacio o salto de línea (la consulta es la palabra actual). Funciona con todos los agentes, también Strata (que usa las skills de Claude Code), y en el chat del orquestador y en las entradas de Enrage. `Ctrl+J` / `Ctrl+K` mueven la selección, `Enter` o `Tab` la insertan (solo reemplazan esa palabra), `Esc` lo cierra. |
| `@` | Abre un selector de archivos del directorio de trabajo con filtro difuso, con las mismas teclas que el de skills. Inserta `@ruta/relativa` (no lee el contenido; para un directorio inserta `@dir/` y sigue navegando). Ignora `.git`, `target`, `node_modules` y lo que liste el `.gitignore` de la raíz; máximo 5000 entradas y profundidad 8. La lista se cachea por directorio, así que los archivos creados durante la sesión no aparecen hasta cambiar de sesión. |
| `AltGr` + tecla | Inserta el carácter (`@ # [ ] { }` y `\|` en teclado español). Windows lo entrega como Ctrl+Alt; `Ctrl` o `Alt` solos con una letra no escriben texto. |

Al elegir un skill se inserta su prefijo según el agente: `/` en Claude Code, Pi, Opencode y Strata, y `$` en Codex.

### Formato Markdown

Las respuestas del agente se pintan con formato: `**negrita**`, `*cursiva*` o `_cursiva_`, `` `código` ``, bloques cercados con tres comillas invertidas, encabezados `#` a `######`, listas con `-`, `*` o `+` y numeradas (`1.` o `1)`) con sangría que se conserva al envolver, citas con `>` y la regla `---`. Las marcas sin cerrar se muestran tal cual mientras llega el texto en streaming. Tus mensajes y los bloques plegables (razonamiento, herramientas, resultados) no se formatean. El parser es propio, sin dependencias (`src/markdown.rs`).

### Agentes (foco en la columna derecha)

| Tecla | Acción |
|---|---|
| `Arriba` / `k` | Agente anterior. |
| `Abajo` / `j` | Agente siguiente. |
| `Enter` | Abrir el detalle del agente seleccionado. |
| `x` | Cerrar el agente seleccionado: se detiene y queda en el panel como detenido. |
| `Supr` / `D` | Borrar el agente. Si está en ejecución o esperando, pide confirmación. |
| Clic izquierdo | Seleccionar la fila pulsada y dar el foco al panel. |
| Clic en el ✕ de la fila | Borrar ese agente (con la misma regla que `Supr`). |

### Detalle de agente

| Tecla | Acción |
|---|---|
| `Esc` | Volver a la vista principal. |
| `Arriba` / `Abajo` | Seleccionar herramienta. |
| `Enter` | Expandir o contraer la herramienta seleccionada. |
| `RePág` / `AvPág` | Desplazar el razonamiento. |

El razonamiento, las herramientas y los resultados son bloques plegables: `Enter` los pliega o despliega (ver [Bloques plegables](#bloques-plegables)).

### Ajustes (F2)

| Tecla | Acción |
|---|---|
| `Arriba` / `Abajo` | Elegir la fila: un adaptador, *Orquestador* o *General*. |
| `Tab` | Siguiente campo de la fila. En Orquestador: Agente, Modelo, Permisos, Args extra. En Claude Code, Codex y Pi: Permisos, Args extra. |
| `Izquierda` / `Derecha` | Cambiar el valor de Permisos, Agente, Modelo o *Reducir animacion*. |
| `Enter` | Igual que `Derecha` en esos campos. En *Args extra* abre la edición de texto. |
| `Esc` o `F2` | Cerrar Ajustes. |
| `q` | Salir de la app. |

En el campo Modelo, *Otro...* abre una entrada de texto.

### Diálogo "Nueva conversación"

| Tecla | Acción |
|---|---|
| `Tab` / `Shift+Tab` | Campo siguiente / anterior. |
| `Arriba` / `Abajo` | Cambiar el agente. En el campo Modelo, recorrer la lista de modelos. |
| `Enter` | Avanzar de campo; en "Crear" crea la conversación; en "Cancelar" cierra. |
| `Esc` | Cancelar. |

### Enrage

Con el foco en el pipeline, el visor o el orquestador:

| Tecla | Acción |
|---|---|
| `Tab` / `Shift+Tab` | Cambiar el foco: pipeline, visor, orquestador. |
| `Izquierda` / `Derecha` | En el pipeline: cambiar de columna. |
| `Arriba` / `Abajo` | En el pipeline: cambiar de tarjeta. En el visor con un archivo: desplazar (también `PgUp`, `PgDn`, `Inicio`, `Fin`). En un chat con bloques: mover el foco entre bloques (ver [Bloques plegables](#bloques-plegables)). |
| `[` / `]` o `Ctrl+Izquierda` / `Ctrl+Derecha` | Con el visor enfocado: cambiar de tab. Desde el pipeline: recorrer los agentes y abrir su tab. |
| `v` | En el pipeline: abrir el archivo de la feature de la tarjeta como tab del visor. |
| `Ctrl+O` | Pedir una ruta (relativa al proyecto) y abrirla como tab. |
| `w` | Cerrar la tab actual del visor. |
| `n` | Abrir el formulario de nueva instancia (rol, tipo de agente, modelo). |
| `Enter` | Con una instancia seleccionada, entrar en modo escritura sobre ella. Con un agente en el visor, entrar en modo escritura. En el formulario de nueva instancia, crea la instancia y abre su tab. |
| `Esc` | En modo escritura, salir de él. Con una instancia lanzada, interrumpirla. En el chat del orquestador, devuelve el foco al pipeline. Si no, salir de Enrage. |
| `o` | Enfocar el chat del orquestador y escribirle. Con un bloque enfocado y desplegado, ejecuta *Abrir* sobre ese bloque (ver [Bloques plegables](#bloques-plegables)). |
| `Ctrl+X` | Interrumpir la instancia seleccionada (también mientras escribes). |
| `r` | Reanudar la instancia seleccionada tras una interrupción (o reintentar el orquestador si no arrancó). |
| `x` | Cerrar la instancia seleccionada (se detiene y se quita del panel). |
| `a` | Asignar la tarjeta seleccionada del pipeline a la instancia seleccionada. |
| Clic izquierdo | Ver [Ratón en Enrage](#ratón). |

**Escritura en Enrage.** Mientras escribes a una instancia o al orquestador, la entrada acepta el mismo cursor que el chat: `Izquierda`/`Derecha`, `Inicio`/`Fin`, `Supr`, `Ctrl`/`Alt` con flechas para mover por palabra, `Arriba`/`Abajo` entre filas, y `Ctrl`/`Alt` con `Backspace` para borrar palabra. `Enter` envía y `Esc` sale del modo escritura.

**Orquestador.** Al activar Enrage se enlaza la conversación activa como orquestador, o se crea la instancia Orquestador si no hay conversación activa. La configuración sale de Ajustes > Orquestador, guardada en `enrage.orchestrator {agent, model, permission_mode, extra_args}` de `config.json`. Por defecto usa Claude Code con `sonnet`, o el primer adaptador disponible (Claude Code, Codex, Pi, Opencode, Strata). Los campos vacíos usan los defaults del adaptador y un modo no soportado por el agente se ignora (Default). La config aplica al relanzar el orquestador con `r`; el panel muestra agente, modelo y la insignia ⚠ YOLO mientras corre. Su chat queda siempre visible debajo del pipeline, a la izquierda. Coordina a los demás con bloques de código cercados con la etiqueta `dragon`, un comando JSON por bloque, que la app ejecuta cuando el bloque está completo y solo si salen del propio orquestador:

```
{"cmd":"spawn","role":"programador","agent":"claude-code","model":"haiku"}
{"cmd":"assign","instance":"programador-1","feature":"007"}
{"cmd":"say","instance":"tester-1","text":"..."}
{"cmd":"close","instance":"programador-1"}
```

Máximo 8 instancias; no puede cerrarse ni escribirse a sí mismo. Cada resultado (OK/ERR) se anota en su transcripción y se le devuelve como "resultados de comandos"; la app le envía además el estado (instancias y pipeline) al empezar y cuando cambia.

Si una instancia está ocupada con su turno, el mensaje que le envías (o que le envía el orquestador) se encola, hasta 16 por instancia, y se entrega cuando termina su turno. Al empezar, el orquestador solo recibe el estado y espera tus instrucciones: no lanza ni asigna nada hasta que se lo pidas.

En el formulario de nueva instancia: `Tab` / `Abajo` cambian de campo, `Shift+Tab` / `Arriba` vuelven, `Izquierda` / `Derecha` cambian el valor, `Backspace` borra el modelo, `Enter` crea y `Esc` cancela.

En modo escritura, `Enter` envía el mensaje a la instancia y `Esc` sale del modo escritura.

### Ratón en Enrage

- **Pipeline**: clic en una columna o tarjeta la selecciona y da el foco al pipeline.
- **Tabs del visor**: clic en la barra de tabs selecciona la tab pulsada.
- **Panel del orquestador**: clic lo enfoca, abre la escritura y coloca el cursor donde has pulsado.
- **Caja de un agente en el visor**: clic entra en modo escritura con el cursor en ese punto.
- **Clic fuera de la caja que estás escribiendo**: sale del modo escritura.
- **Bloques plegables**: clic en la fila de un bloque lo pliega o despliega.
- **Rueda**: desplaza el panel del orquestador si está bajo el cursor; si no, la tab de archivo o sesión del visor.

### Bloques plegables

El razonamiento, las herramientas y los resultados se muestran como bloques plegables en el chat, en el panel del orquestador y en las tabs de agente de Enrage.

- Foco: `Arriba` / `Abajo` (o `k` / `j` con el foco en un bloque) mueven el foco entre bloques. En el chat normal solo funcionan con la entrada vacía. `Esc` quita el foco.
- `Enter` pliega o despliega el bloque enfocado.
- `+` / `=` despliegan todos, `-` pliega todos.
- Con un bloque enfocado y desplegado: `v` Ver, `g` Guardar, `o` Abrir y `c` Copiar.

Caveats en Enrage: mientras hay bloques en el chat que tiene el foco, `Arriba` / `Abajo` mueven el foco entre bloques en lugar de cambiar de tarjeta o desplazar. Y `o` ejecuta *Abrir* sobre el bloque enfocado y desplegado, así que para escribir al orquestador con un bloque enfocado hay que quitar antes el foco con `Esc` o usar el clic.

## Ratón

- **Clic izquierdo**: selecciona la fila de conversaciones o agentes y da el foco al panel. En el chat, coloca el cursor en la entrada o pliega/despliega un bloque. En Enrage, ver [Ratón en Enrage](#ratón-en-enrage).
- **Clic en el ✕**: pide confirmación para borrar la conversación o el agente de esa fila.
- **Rueda**: desplaza el chat 3 líneas; en el detalle de agente, el razonamiento; en Ajustes, mueve la fila seleccionada; en el visor de archivos, el texto; en Enrage, la zona bajo el cursor. Con un diálogo o confirmación abiertos, la rueda no hace nada.

## Ajustes

`F2` abre **Ajustes**. La lista de arriba muestra los adaptadores (Strata, Claude Code, Codex, Pi, Opencode) con su estado: conectado, no instalado o error, junto con un detalle del seleccionado. Las comprobaciones se hacen en segundo plano: Strata por HTTP con un timeout de 2 segundos y los CLI buscando su ejecutable en el `PATH`.

Debajo hay tres filas que se pueden editar:

- **Orquestador** (Enrage): agente, modelo, permisos y args extra del orquestador. Cada cambio se guarda al instante y aplica al relanzar el orquestador. Cambiar de agente reinicia modelo y permisos a los defaults de ese agente.
- **Adaptador seleccionado** (Claude Code, Codex y Pi): permisos y args extra para todas sus instancias. Strata y Opencode muestran *no aplica* en estos campos, porque no usan opciones de lanzamiento.
- **General**: *Reducir animacion*. Quita el barrido de transición al entrar o salir de Enrage. `DRAGON_REDUCED_MOTION=1` la fuerza.

La insignia **⚠ YOLO** aparece en el panel de agentes y en el panel del orquestador mientras corre en modo YOLO, es decir, sin pedir permiso.

## Pruebas

```bash
cargo test
```

Ejecuta las pruebas del crate: unas 690 en total, de las que 687 se ejecutan por defecto y 4 de humo se omiten. Los adaptadores se sustituyen por fakes (`FakeAdapter` y `AdapterFactory`), así que estas pruebas no abren red ni lanzan procesos.

Las pruebas de humo contra los adaptadores reales están marcadas como `#[ignore]` y necesitan los agentes instalados y en marcha. Se ejecutan a mano:

```bash
cargo test -- --ignored smoke --nocapture
```

Hay cuatro pruebas de humo: Strata, Claude Code, Codex y Pi.

## Estructura del repositorio

Módulos principales (no exhaustivo):

```
src/
  main.rs          Arranque, bucle principal y terminal (crossterm)
  app.rs           Estado de la aplicación y enrutado de teclas y ratón
  app/lifecycle.rs Cerrar y borrar conversaciones y agentes
  ui.rs            Layout de tres columnas y barra de estado
  live.rs          Hub: adaptadores por conversación y canal hacia la UI
  dialog.rs        Diálogo "Nueva conversación"
  settings.rs      Pantalla de Ajustes (adaptadores, orquestador y general)
  enrage.rs        Modo Enrage: pipeline, orquestador y visor
  enrage_viewer.rs Visor de Enrage: tabs de agentes y archivos
  pipeline.rs      Vista del pipeline de features
  orchestrator.rs  Orquestador: comandos dragon, cola de mensajes y estado
  interact.rs      Interacción con las instancias de Enrage
  blocks.rs        Bloques plegables (razonamiento, herramientas, resultados)
  chat_filter.rs   Filtro de ruido del chat del orquestador
  text_input.rs    Caja de texto con cursor (chat y Enrage)
  picker.rs        Selector de preguntas del agente
  skills.rs        Skills con / (Claude Code, Pi, Opencode, Strata) y $ (Codex)
  completion.rs    Detección del disparador (/ o @) de las completaciones
  files.rs         Archivos del cwd con @: escaneo, filtro difuso y caché
  markdown.rs      Parser y render de Markdown para las respuestas del agente
  usage.rs         Barra de uso (Claude Code y Codex)
  stitch.rs        Enlaces y miniaturas de pantallas de Stitch
  config.rs        Configuración (config.json), permisos y args
  actions.rs       Acciones de bloques y apertura de archivos
  transition.rs    Animación de transición al entrar y salir de Enrage
  theme.rs         Paleta de colores del tema
  agent/           Adaptadores y eventos normalizados
  session/         Almacenamiento de sesiones (JSONL)
  panels/          Paneles: agentes, detalle y roles
  roles/           Roles y pool de instancias de Enrage
  harness/         Lectura del flujo de features (watcher y parser)
docs/design/       Referencia de diseño (DESIGN.md)
```

## Estado del proyecto

**Alfa, v0.1.0.** Funciona en Windows 11 con los adaptadores descritos, pero la interfaz y los formatos pueden cambiar sin aviso. Hay tags de prueba (`v0.1.0-alpha.*` y `v0.1.0-canary.*`).

Limitaciones conocidas:

- Solo Windows 11.
- Las miniaturas de Stitch se muestran como texto por defecto; como imagen solo con `DRAGON_IMAGES=1`. La app lee `stitch/<id>.png` del almacenamiento de sesiones, pero todavía no hay descarga de esas imágenes.
- La etapa de Kanban por tarjeta no tiene fuente de datos: el pipeline usa el estado de la feature.
- La pantalla de Ajustes edita la configuración del orquestador, los permisos y args extra de Claude Code, Codex y Pi, y la opción de animación; el resto es solo estado.
- El adaptador de Opencode necesita que el servidor esté arrancado a mano.

Hoja de ruta a corto plazo:

- Fuente de datos para la etapa Kanban de cada tarjeta.
- Descarga de las imágenes de Stitch para las miniaturas.

## Capturas

Capturas reales de la TUI en ejecución (Windows 11, terminal de 140 columnas).

**Bienvenida**: estado vacío con el dragón y la ayuda de teclas.

![Pantalla de bienvenida](docs/screenshots/01-bienvenida.png)

**Nueva conversación** (`Ctrl+N`): agente, modelo, directorio y título.

![Diálogo de nueva conversación](docs/screenshots/02-nueva-conversacion.png)

**Chat en vivo** con tres columnas: conversaciones, chat y agentes en ejecución con sus contadores.

![Chat con un agente de Strata](docs/screenshots/03-chat.png)

**Detalle de agente** (`Tab` hasta Agentes y `Enter`): razonamiento, herramientas y subagentes.

![Detalle de un agente](docs/screenshots/04-detalle-agente.png)

**Ajustes** (`F2`): estado de los adaptadores y modo de permisos por agente.

![Pantalla de ajustes](docs/screenshots/05-ajustes.png)

**Modo Enrage** (`Ctrl+E`): pipeline de features por etapas.

![Modo Enrage](docs/screenshots/06-enrage.png)

### Regenerar las capturas

Las capturas se generan ejecutando la TUI real dentro de un pseudo-terminal (ConPTY), emulando la pantalla y dibujándola como PNG; no se fotografía ninguna ventana. Con `cargo build --release` hecho y Python 3.13:

```powershell
tools/screenshots/run.ps1                    # todas las escenas
python tools/screenshots/capture.py --scene 03   # solo una (usa el venv de tools/screenshots)
```

Usa un `%APPDATA%` temporal, así que no toca tus sesiones. La escena de chat necesita Strata en `127.0.0.1:8080` y se omite si no responde.

## Contribuir

1. Haz un fork y crea una rama a partir de `main`.
2. Antes de abrir un pull request, pasa las comprobaciones del proyecto:

   ```bash
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```

3. Cambios de comportamiento visible: describe en el PR qué cambia en la interfaz y añade o actualiza las pruebas correspondientes.
4. Los adaptadores nuevos deben implementar `AgentAdapter` y traducir su salida a `AgentEvent`, con pruebas que usen streams grabados o fakes.
