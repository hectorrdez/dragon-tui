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
- Panel de agentes en vivo con estado (en ejecución, inactivo, error) y contadores.
- Vista de detalle de un agente: razonamiento, herramientas (colapsables) y árbol de subagentes.
- Diálogo "Nueva conversación" para elegir agente, modelo, directorio y título.
- Pantalla de Ajustes que comprueba qué adaptadores están instalados o conectados.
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
- `Usage { input_tokens, output_tokens }`: consumo de tokens.
- `SubagentSpawn { id, parent_id, name }`: creación de subagentes.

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
3. **Agentes**: agentes que están ejecutándose, con su estado y contadores.

Una barra inferior muestra las teclas disponibles en cada momento.

### Detalle de agente

Al abrir un agente del panel (Enter), su vista ocupa las tres columnas y muestra: cabecera (agente, modelo, estado, tokens y coste), la sección de razonamiento, la lista de herramientas (expandibles) y el árbol de subagentes.

### Modo Enrage

Enrage (`src/enrage.rs`) reemplaza el área principal por tres zonas (más el chat del orquestador a la derecha):

- **Pipeline** (arriba): las features de un flujo de trabajo en cuatro columnas, *Refinar*, *Implementar*, *Testear* y *Desplegar*, con el estado de cada tarjeta.
- **Visor** (abajo, `src/enrage_viewer.rs`): barra de tabs donde cada tab es la sesión en vivo de un agente (detalle, transcripción y entrada de texto) o un archivo de solo lectura (números de línea, scroll, límite de 1 MB con aviso, binarios rechazados, solo rutas dentro del proyecto). El orquestador no se duplica en el visor.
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
        |   +-- Enrage: pipeline + visor                | AgentAdapter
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

## Atajos de teclado

Verificados contra `src/app.rs`, `src/interact.rs`, `src/dialog.rs`, `src/panels/` y `src/settings.rs`.

### Global

| Tecla | Acción |
|---|---|
| `Ctrl+C` | Salir (siempre). |
| `q` | Salir, cuando el foco no está en el chat ni hay un diálogo o detalle abierto. En Ajustes y en Enrage (fuera de escritura) también sale. |
| `Tab` / `Shift+Tab` | Cambiar el foco entre Conversaciones, Chat y Agentes. |
| `F2` | Abrir o cerrar Ajustes. |
| `Ctrl+N` | Abrir el diálogo "Nueva conversación". |
| `Ctrl+J` / `Ctrl+K` | Con el selector de skills abierto, mover la selección abajo / arriba. Las letras sin Ctrl filtran la lista. |
| `Ctrl+E` | Activar o desactivar Enrage (solo si hay un flujo de features en el directorio). |
| `E` | Igual que `Ctrl+E`, pero solo cuando el foco no está en el chat. Dentro del chat, `E` escribe la letra. |

### Conversaciones (foco en la columna izquierda)

| Tecla | Acción |
|---|---|
| `Arriba` / `k` | Conversación anterior. |
| `Abajo` / `j` | Conversación siguiente. |
| `Enter` | Abrir la conversación seleccionada. |

### Chat (foco en el chat)

| Tecla | Acción |
|---|---|
| Letras, números, símbolos | Escribir en la caja de entrada. |
| `Enter` | Enviar el mensaje. |
| `Shift+Enter` / `Alt+Enter` | Nueva línea en la entrada. |
| `Backspace` | Borrar el último carácter. |
| `RePág` / `AvPág` | Desplazar el chat 5 líneas. |

### Agentes (foco en la columna derecha)

| Tecla | Acción |
|---|---|
| `Arriba` / `k` | Agente anterior. |
| `Abajo` / `j` | Agente siguiente. |
| `Enter` | Abrir el detalle del agente seleccionado. |
| Clic izquierdo | Seleccionar la fila pulsada y dar el foco al panel. |

### Detalle de agente

| Tecla | Acción |
|---|---|
| `Esc` | Volver a la vista principal. |
| `Arriba` / `Abajo` | Seleccionar herramienta. |
| `Enter` | Expandir o contraer la herramienta seleccionada. |
| `RePág` / `AvPág` | Desplazar el razonamiento. |

### Ajustes (F2)

| Tecla | Acción |
|---|---|
| `Arriba` / `Abajo` | Elegir adaptador o la fila Orquestador. |
| `Tab` | En Orquestador: siguiente campo (Agente, Modelo, Permisos, Args extra). |
| `Izquierda` / `Derecha` / `Enter` | Ciclar el valor del campo. En Modelo, "Otro..." abre entrada de texto. |
| `Esc` o `F2` | Cerrar Ajustes. |
| `q` | Salir de la app. |

### Diálogo "Nueva conversación"

| Tecla | Acción |
|---|---|
| `Tab` / `Shift+Tab` | Campo siguiente / anterior. |
| `Arriba` / `Abajo` | Cambiar el agente. |
| `Enter` | Avanzar de campo; en "Crear" crea la conversación; en "Cancelar" cierra. |
| `Esc` | Cancelar. |

### Enrage

Con el foco en el pipeline, el visor o el orquestador:

| Tecla | Acción |
|---|---|
| `Tab` / `Shift+Tab` | Cambiar el foco: pipeline, visor, orquestador. |
| `Izquierda` / `Derecha` | En el pipeline: cambiar de columna. |
| `Arriba` / `Abajo` | En el pipeline: cambiar de tarjeta. En el visor con un archivo: desplazar (también `PgUp`, `PgDn`, `Inicio`, `Fin`). |
| `[` / `]` o `Ctrl+Izquierda` / `Ctrl+Derecha` | Con el visor enfocado: cambiar de tab. Desde el pipeline: recorrer los agentes y abrir su tab. |
| `v` | En el pipeline: abrir el archivo de la feature de la tarjeta como tab del visor. |
| `Ctrl+O` | Pedir una ruta (relativa al proyecto) y abrirla como tab. |
| `w` | Cerrar la tab actual del visor. |
| `n` | Abrir el formulario de nueva instancia (rol, tipo de agente, modelo). |
| `Enter` | En una tarjeta con agente asignado, abrir su tab. Con un agente en el visor, entrar en modo escritura. En el formulario de nueva instancia, crea la instancia y abre su tab. |
| `Esc` | En modo escritura, salir de él. Con una instancia lanzada, interrumpirla. Si no, salir de Enrage. |
| `o` | Enfocar el chat del orquestador y escribirle (`Esc` devuelve el foco al pipeline). |
| `Ctrl+X` | Interrumpir la instancia seleccionada. |
| `r` | Reanudar la instancia seleccionada tras una interrupción (o reintentar el orquestador si no arrancó). |
| `x` | Cerrar la instancia seleccionada (se detiene y se quita del panel). |
| `a` | Asignar la tarjeta seleccionada del pipeline a la instancia seleccionada. |
| Clic izquierdo | Dar el foco al pipeline o al visor y, sobre la barra de tabs, seleccionar la tab pulsada. |

**Orquestador.** Al activar Enrage se crea y lanza solo la instancia Orquestador (configurable en Ajustes > Orquestador, guardado en `enrage.orchestrator {agent, model, permission_mode, extra_args}` de `config.json`; por defecto Claude Code `sonnet`, o el primer adaptador disponible. Los campos vacíos usan los defaults del adaptador y un modo no soportado por el agente se ignora (Default). La config aplica al relanzar el orquestador con `r`; el panel muestra agente, modelo y la insignia ⚠ YOLO). Su chat queda siempre visible a la derecha. Coordina a los demás con bloques de código cercados con la etiqueta `dragon`, un comando JSON por bloque, que la app ejecuta cuando el bloque está completo y solo si salen del propio orquestador:

```
{"cmd":"spawn","role":"programador","agent":"claude-code","model":"haiku"}
{"cmd":"assign","instance":"programador-1","feature":"007"}
{"cmd":"say","instance":"tester-1","text":"..."}
{"cmd":"close","instance":"programador-1"}
```

Máximo 8 instancias; no puede cerrarse ni escribirse a sí mismo. Cada resultado (OK/ERR) se anota en su transcripción y se le devuelve como "resultados de comandos"; la app le envía además el estado (instancias y pipeline) al empezar y cuando cambia.

En el formulario de nueva instancia: `Tab` / `Abajo` cambian de campo, `Shift+Tab` / `Arriba` vuelven, `Izquierda` / `Derecha` cambian el valor, `Backspace` borra el modelo, `Enter` crea y `Esc` cancela.

En modo escritura, `Enter` envía el mensaje a la instancia y `Esc` sale del modo escritura.

La rueda del ratón no tiene acción asignada.

## Ajustes

`F2` abre la pantalla **Ajustes > Adaptadores**. Muestra la lista de adaptadores (Strata, Claude Code, Codex, Pi, Opencode) con su estado: conectado, no instalado o error, junto con un detalle del seleccionado. Las comprobaciones se hacen en segundo plano: Strata por HTTP con un timeout de 2 segundos y los CLI buscando su ejecutable en el `PATH`.

La fila **Orquestador** (Enrage) permite editar agente, modelo, permisos y args extra del orquestador; cada cambio se guarda al instante y aplica al relanzar el orquestador. Cambiar de agente reinicia modelo y permisos a los defaults de ese agente.

## Pruebas

```bash
cargo test
```

Ejecuta las pruebas unitarias del crate (más de 290). Los adaptadores se sustituyen por fakes (`FakeAdapter` y `AdapterFactory`), así que estas pruebas no abren red ni lanzan procesos.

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
  ui.rs            Layout de tres columnas y barra de estado
  live.rs          Hub: adaptadores por conversación y canal hacia la UI
  dialog.rs        Diálogo "Nueva conversación"
  settings.rs      Pantalla de Ajustes (estado de adaptadores)
  enrage.rs        Modo Enrage: pipeline y visor inferior
  enrage_viewer.rs Visor de Enrage: tabs de agentes y archivos
  pipeline.rs      Vista del pipeline de features
  interact.rs      Interacción con las instancias de Enrage
  transition.rs    Animación de transición al entrar y salir de Enrage
  stitch.rs        Enlaces y miniaturas de pantallas de Stitch (módulo preparado)
  theme.rs         Paleta de colores del tema
  agent/           Adaptadores y eventos normalizados
  session/         Almacenamiento de sesiones (JSONL)
  panels/          Paneles: agentes, detalle y roles
  roles/           Roles y pool de instancias de Enrage
docs/design/       Referencia de diseño (DESIGN.md)
```

## Estado del proyecto

**Alfa, v0.1.0.** Funciona en Windows 11 con los adaptadores descritos, pero la interfaz y los formatos pueden cambiar sin aviso.

Limitaciones conocidas:

- Solo Windows 11.
- Las miniaturas de Stitch en el chat están implementadas como módulo, pero todavía no están conectadas a la interfaz.
- La pantalla de Ajustes solo edita la configuración del orquestador; el resto es solo estado.
- El adaptador de Opencode necesita que el servidor esté arrancado a mano.

Hoja de ruta a corto plazo:

- Conectar las miniaturas de Stitch al chat, con fallback a recuadro con título y enlace.
- Publicar la primera versión con capturas de pantalla.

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
