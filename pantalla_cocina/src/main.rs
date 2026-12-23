#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Pantalla de comandas para cocina: ventana nativa ultra liviana.
//! Consulta cada 3 s a /api/cocina/pantalla (Render) y dibuja las comandas.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::monitor::MonitorHandle;
use winit::window::{Fullscreen, Window, WindowId};

// ---------------------------------------------------------------- config
#[derive(Clone, Default)]
struct Config {
    url: String,
    token: String,
    pantalla: Option<usize>, // 1-based
}

fn config_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("config.txt")))
        .unwrap_or_else(|| PathBuf::from("config.txt"))
}

fn cargar_config() -> Config {
    let path = config_path();
    if !path.exists() {
        let _ = std::fs::write(&path, "url=https://sistcontcoffe.onrender.com\ntoken=\npantalla=\n");
    }
    let mut c = Config::default();
    for l in std::fs::read_to_string(&path).unwrap_or_default().lines() {
        if let Some((k, v)) = l.split_once('=') {
            let v = v.trim().to_string();
            match k.trim() {
                "url" => c.url = v,
                "token" => c.token = v,
                "pantalla" => c.pantalla = v.parse().ok(),
                _ => {}
            }
        }
    }
    c
}

fn guardar_config(c: &Config) {
    let p = c.pantalla.map(|n| n.to_string()).unwrap_or_default();
    let _ = std::fs::write(config_path(), format!("url={}\ntoken={}\npantalla={}\n", c.url, c.token, p));
}

// ---------------------------------------------------------------- datos
struct Item {
    nombre: String,
    cantidad: f64,
    cocina: bool,
    precio: f64,
}

struct Pedido {
    id: i64,
    mesa: String,
    pendiente: bool,
    hace: u64, // segundos al momento de recibirlo
    items: Vec<Item>,
}

struct Mostrada {
    mesa: String,
    orden_id: i64,
    items: Vec<Item>,
}

struct Datos {
    pedidos: Vec<Pedido>,
    mostrada: Option<Mostrada>,
}

enum UserEvent {
    Datos(Result<Datos, String>),
}

fn parsear_items(v: &serde_json::Value) -> Vec<Item> {
    v.as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
        .iter()
        .map(|i| Item {
            nombre: i["nombre"].as_str().unwrap_or("").to_string(),
            cantidad: i["cantidad"].as_f64().unwrap_or(1.0),
            cocina: i["cocina"].as_bool().unwrap_or(false),
            precio: i["precio"].as_f64().unwrap_or(0.0),
        })
        .collect()
}

fn parsear(v: &serde_json::Value) -> Datos {
    let mostrada = v["mostrada"].as_object().map(|_| Mostrada {
        mesa: v["mostrada"]["mesa"].as_str().unwrap_or("").to_string(),
        orden_id: v["mostrada"]["orden_id"].as_i64().unwrap_or(0),
        items: parsear_items(&v["mostrada"]["items"]),
    });
    Datos { pedidos: parsear_pedidos(&v["pedidos"]), mostrada }
}

fn parsear_pedidos(v: &serde_json::Value) -> Vec<Pedido> {
    let mut out = Vec::new();
    for p in v.as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        out.push(Pedido {
            id: p["id"].as_i64().unwrap_or(0),
            mesa: p["mesa"].as_str().unwrap_or("").to_string(),
            pendiente: p["pendiente"].as_bool().unwrap_or(false),
            hace: p["hace_seg"].as_u64().unwrap_or(0),
            items: p["productos"]
                .as_array()
                .map(|a| a.as_slice())
                .unwrap_or(&[])
                .iter()
                .map(|i| Item {
                    nombre: i["nombre"].as_str().unwrap_or("").to_string(),
                    cantidad: i["cantidad"].as_f64().unwrap_or(1.0),
                    cocina: i["cocina"].as_bool().unwrap_or(false),
                    precio: 0.0,
                })
                .collect(),
        });
    }
    out
}

fn consultar(agent: &ureq::Agent, url: &str, token: &str) -> Result<Datos, String> {
    let resp = agent
        .get(&format!("{}/api/cocina/pantalla", url.trim_end_matches('/')))
        .set("X-Cocina-Token", token)
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(401, _) => "Token incorrecto".to_string(),
            ureq::Error::Status(c, _) => format!("Servidor respondió {c}"),
            _ => "Sin conexión".to_string(),
        })?;
    let v: serde_json::Value = serde_json::from_reader(resp.into_reader()).map_err(|e| e.to_string())?;
    Ok(parsear(&v))
}

fn trabajador(url: String, token: String, proxy: EventLoopProxy<UserEvent>) {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build();
    loop {
        if proxy.send_event(UserEvent::Datos(consultar(&agent, &url, &token))).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

fn alarma() {
    #[cfg(windows)]
    std::thread::spawn(|| unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::Beep;
        for (f, ms) in [(880, 160), (1175, 160), (880, 160), (1175, 320)] {
            Beep(f, ms);
        }
    });
}

// ---------------------------------------------------------------- dibujo
struct Canvas {
    reg: fontdue::Font,
    bold: fontdue::Font,
    cache: HashMap<(char, u32, bool), (fontdue::Metrics, Vec<u8>)>,
}

fn cargar_fuente(nombres: &[&str]) -> Option<fontdue::Font> {
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    for n in nombres {
        if let Ok(b) = std::fs::read(format!("{dir}\\Fonts\\{n}")) {
            if let Ok(f) = fontdue::Font::from_bytes(b, fontdue::FontSettings::default()) {
                return Some(f);
            }
        }
    }
    None
}

impl Canvas {
    fn nuevo() -> Canvas {
        let reg = cargar_fuente(&["segoeui.ttf", "arial.ttf", "tahoma.ttf"]).expect("no hay fuente del sistema");
        let bold = cargar_fuente(&["segoeuib.ttf", "arialbd.ttf", "tahomabd.ttf"]).unwrap_or_else(|| {
            cargar_fuente(&["segoeui.ttf", "arial.ttf", "tahoma.ttf"]).unwrap()
        });
        Canvas { reg, bold, cache: HashMap::new() }
    }

    fn glyph(&mut self, c: char, size: f32, bold: bool) -> &(fontdue::Metrics, Vec<u8>) {
        let key = (c, size.round() as u32, bold);
        if !self.cache.contains_key(&key) {
            let f = if bold { &self.bold } else { &self.reg };
            let g = f.rasterize(c, size.round());
            self.cache.insert(key, g);
        }
        &self.cache[&key]
    }

    fn ancho(&mut self, t: &str, size: f32, bold: bool) -> f32 {
        t.chars().map(|c| self.glyph(c, size, bold).0.advance_width).sum()
    }

    fn recortar(&mut self, t: &str, max: f32, size: f32, bold: bool) -> String {
        if self.ancho(t, size, bold) <= max {
            return t.to_string();
        }
        let mut s: Vec<char> = t.chars().collect();
        while !s.is_empty() {
            s.pop();
            let cand: String = s.iter().collect::<String>() + "…";
            if self.ancho(&cand, size, bold) <= max {
                return cand;
            }
        }
        String::new()
    }

    #[allow(clippy::too_many_arguments)]
    fn texto(&mut self, buf: &mut [u32], w: usize, h: usize, x: f32, y: f32, t: &str, size: f32, color: u32, bold: bool) -> f32 {
        let asc = {
            let f = if bold { &self.bold } else { &self.reg };
            f.horizontal_line_metrics(size.round()).map(|m| m.ascent).unwrap_or(size * 0.9)
        };
        let base = y + asc;
        let mut pen = x;
        for c in t.chars() {
            let (m, bmp) = self.glyph(c, size, bold);
            let gx = (pen + m.xmin as f32).round() as i32;
            let gy = (base - m.height as f32 - m.ymin as f32).round() as i32;
            for row in 0..m.height {
                let py = gy + row as i32;
                if py < 0 || py >= h as i32 {
                    continue;
                }
                for col in 0..m.width {
                    let cov = bmp[row * m.width + col] as u32;
                    let px = gx + col as i32;
                    if cov == 0 || px < 0 || px >= w as i32 {
                        continue;
                    }
                    let d = &mut buf[py as usize * w + px as usize];
                    *d = mezcla(*d, color, cov);
                }
            }
            pen += m.advance_width;
        }
        pen - x
    }
}

fn mezcla(dst: u32, src: u32, a: u32) -> u32 {
    let ch = |s: u32, d: u32| (s * a + d * (255 - a)) / 255;
    let r = ch((src >> 16) & 255, (dst >> 16) & 255);
    let g = ch((src >> 8) & 255, (dst >> 8) & 255);
    let b = ch(src & 255, dst & 255);
    (r << 16) | (g << 8) | b
}

fn rect(buf: &mut [u32], w: usize, h: usize, x: f32, y: f32, rw: f32, rh: f32, color: u32) {
    let x0 = (x.round() as i32).max(0) as usize;
    let y0 = (y.round() as i32).max(0) as usize;
    let x1 = ((x + rw).round() as i32).clamp(0, w as i32) as usize;
    let y1 = ((y + rh).round() as i32).clamp(0, h as i32) as usize;
    for yy in y0..y1 {
        buf[yy * w + x0.min(x1)..yy * w + x1].fill(color);
    }
}

fn hace_txt(seg: u64) -> String {
    match seg {
        0..=59 => "ahora".into(),
        60..=3599 => format!("hace {} min", seg / 60),
        _ => format!("hace {} h", seg / 3600),
    }
}

fn cant_txt(c: f64) -> String {
    if c.fract() == 0.0 {
        format!("{}", c as i64)
    } else {
        format!("{c}")
    }
}

fn dibujar_comandas(cv: &mut Canvas, buf: &mut [u32], w: usize, h: usize, pedidos: &[Pedido], recibido: Instant, estado: &str) {
    buf.fill(0x101010);
    let s = (h as f32 / 800.0).max(0.6);
    let barra = 64.0 * s;
    rect(buf, w, h, 0.0, 0.0, w as f32, barra, 0x1c1c1c);
    cv.texto(buf, w, h, 24.0 * s, 10.0 * s, "COMANDAS", 36.0 * s, 0xFFFFFF, true);
    cv.texto(buf, w, h, 290.0 * s, 20.0 * s, "M: elegir pantalla   Esc: salir", 20.0 * s, 0x777777, false);

    let transcurrido = recibido.elapsed().as_secs();
    let mut orden: Vec<(&Pedido, u64)> = pedidos.iter().map(|p| (p, p.hace + transcurrido)).collect();
    // Pendientes primero (la más vieja arriba); luego las cobradas recientes.
    orden.sort_by(|a, b| b.0.pendiente.cmp(&a.0.pendiente).then(if a.0.pendiente { b.1.cmp(&a.1) } else { a.1.cmp(&b.1) }));
    let npend = orden.iter().filter(|(p, _)| p.pendiente).count();

    let gap = 16.0 * s;
    let cols = (((w as f32 - gap) / (440.0 * s + gap)).floor() as usize).max(1);
    let cw = (w as f32 - gap * (cols as f32 + 1.0)) / cols as f32;
    let mut altos = vec![barra + gap; cols];
    let (cab, linea, pad) = (72.0 * s, 40.0 * s, 12.0 * s);
    let mut ocultas = 0;

    for (p, edad) in &orden {
        let ch = cab + pad + p.items.len() as f32 * linea + pad;
        let (ci, _) = altos.iter().enumerate().min_by(|a, b| a.1.partial_cmp(b.1).unwrap()).unwrap();
        let x = gap + ci as f32 * (cw + gap);
        let y = altos[ci];
        if y + ch > h as f32 {
            ocultas += 1;
        }
        let (color_cab, color_txt) = if p.pendiente {
            (if *edad < 300 { 0x2E7D32 } else if *edad < 600 { 0xB26A00 } else { 0xC62828 }, true)
        } else {
            (0x4a4a4a, false)
        };
        rect(buf, w, h, x, y, cw, ch, 0x262626);
        rect(buf, w, h, x, y, cw, cab, color_cab);
        let mesa = if !p.mesa.is_empty() && p.mesa.chars().all(|c| c.is_ascii_digit()) {
            format!("MESA {}", p.mesa)
        } else {
            p.mesa.to_uppercase()
        };
        cv.texto(buf, w, h, x + 14.0 * s, y + 12.0 * s, &mesa, 36.0 * s, 0xFFFFFF, true);
        let der = format!("#{}  {}", p.id, hace_txt(*edad));
        let dw = cv.ancho(&der, 22.0 * s, false);
        cv.texto(buf, w, h, x + cw - dw - 14.0 * s, y + 24.0 * s, &der, 22.0 * s, 0xFFFFFF, false);
        for (i, it) in p.items.iter().enumerate() {
            let iy = y + cab + pad + i as f32 * linea;
            let col = if !color_txt { 0x808080 } else if it.cocina { 0xFFFFFF } else { 0xB0B0B0 };
            let q = format!("{} x", cant_txt(it.cantidad));
            let qw = cv.texto(buf, w, h, x + 14.0 * s, iy, &q, 28.0 * s, 0xFFD54F.min(if color_txt { 0xFFD54F } else { 0x808080 }), true);
            let nombre = cv.recortar(&it.nombre, cw - 40.0 * s - qw.max(60.0 * s), 28.0 * s, it.cocina);
            cv.texto(buf, w, h, x + 24.0 * s + qw.max(60.0 * s), iy, &nombre, 28.0 * s, col, it.cocina);
        }
        altos[ci] += ch + gap;
    }

    let (txt, col) = if !estado.is_empty() {
        (estado.to_string(), 0xFF5252)
    } else if ocultas > 0 {
        (format!("{npend} pendientes  ·  +{ocultas} sin espacio"), 0xFFD54F)
    } else {
        (format!("{npend} pendientes"), 0xA5D6A7)
    };
    let tw = cv.ancho(&txt, 26.0 * s, true);
    cv.texto(buf, w, h, w as f32 - tw - 24.0 * s, 18.0 * s, &txt, 26.0 * s, col, true);
}

fn bs(v: f64) -> String {
    format!("{:.2}", v)
}

fn dibujar_mostrada(cv: &mut Canvas, buf: &mut [u32], w: usize, h: usize, m: &Mostrada, estado: &str) {
    buf.fill(0x101010);
    let s = (h as f32 / 800.0).max(0.6);
    let wf = w as f32;
    let margen = 30.0 * s;
    // Cabecera: mesa a la izquierda, número de orden a la derecha.
    let cab = 96.0 * s;
    rect(buf, w, h, 0.0, 0.0, wf, cab, 0x2E7D32);
    let mesa = if !m.mesa.is_empty() && m.mesa.chars().all(|c| c.is_ascii_digit()) {
        format!("MESA {}", m.mesa)
    } else if m.mesa.is_empty() {
        "COMANDA".to_string()
    } else {
        m.mesa.to_uppercase()
    };
    cv.texto(buf, w, h, margen, 10.0 * s, &mesa, 66.0 * s, 0xFFFFFF, true);
    if m.orden_id > 0 {
        let t = format!("#{}", m.orden_id);
        let tw = cv.ancho(&t, 34.0 * s, false);
        cv.texto(buf, w, h, wf - tw - margen, 32.0 * s, &t, 34.0 * s, 0xFFFFFF, false);
    }

    // Totales.
    let subtotal: f64 = m.items.iter().filter(|i| i.precio >= 0.0).map(|i| i.precio * i.cantidad).sum();
    let descuento: f64 = m.items.iter().filter(|i| i.precio < 0.0).map(|i| -i.precio * i.cantidad).sum();
    let total = subtotal - descuento;
    let pie = if descuento > 0.0 { 190.0 * s } else { 120.0 * s };

    // Columnas: Cant | Producto | P. unit. | Subtotal (alineadas a la derecha las de dinero).
    let x_cant = margen;
    let x_sub = wf - margen;
    let x_pu = wf - margen - 240.0 * s;
    let x_nom = margen + 120.0 * s;
    let tit = 40.0 * s;
    let y_tit = cab;
    rect(buf, w, h, 0.0, y_tit, wf, tit, 0x1c1c1c);
    let ft = 22.0 * s;
    cv.texto(buf, w, h, x_cant, y_tit + 8.0 * s, "CANT.", ft, 0x9E9E9E, true);
    cv.texto(buf, w, h, x_nom, y_tit + 8.0 * s, "PRODUCTO", ft, 0x9E9E9E, true);
    for (t, xr) in [("P. UNIT. (Bs)", x_pu), ("SUBTOTAL (Bs)", x_sub)] {
        let tw = cv.ancho(t, ft, true);
        cv.texto(buf, w, h, xr - tw, y_tit + 8.0 * s, t, ft, 0x9E9E9E, true);
    }

    // Filas: el tamaño se ajusta para que quepan todas.
    let top = y_tit + tit;
    let disp = h as f32 - top - pie;
    let n = m.items.len().max(1) as f32;
    let size = (50.0 * s).min(disp / (n * 1.4));
    let alto = size * 1.4;
    for (i, it) in m.items.iter().enumerate() {
        let y = top + i as f32 * alto;
        if i % 2 == 1 {
            rect(buf, w, h, 0.0, y, wf, alto, 0x181818);
        }
        let ty = y + (alto - size) / 2.0;
        let neg = it.precio < 0.0;
        let col = if neg { 0xFF8A80 } else { 0xFFFFFF };
        cv.texto(buf, w, h, x_cant, ty, &format!("{} x", cant_txt(it.cantidad)), size, if neg { 0xFF8A80 } else { 0xFFD54F }, true);
        let nombre = cv.recortar(&it.nombre, x_pu - x_nom - 230.0 * s, size, it.cocina);
        cv.texto(buf, w, h, x_nom, ty, &nombre, size, col, it.cocina);
        let p = bs(it.precio);
        let pw = cv.ancho(&p, size, false);
        cv.texto(buf, w, h, x_pu - pw, ty, &p, size, 0xBDBDBD, false);
        let st = bs(it.precio * it.cantidad);
        let sw = cv.ancho(&st, size, true);
        cv.texto(buf, w, h, x_sub - sw, ty, &st, size, col, true);
    }

    // Pie: subtotal / descuento (si hay) y TOTAL grande.
    let py = h as f32 - pie;
    rect(buf, w, h, 0.0, py, wf, pie, 0x1c1c1c);
    rect(buf, w, h, 0.0, py, wf, 3.0 * s, 0x2E7D32);
    let mut y = py + 12.0 * s;
    if descuento > 0.0 {
        for (t, v, c) in [("Subtotal", format!("Bs {}", bs(subtotal)), 0xBDBDBD), ("Descuento", format!("-Bs {}", bs(descuento)), 0xFF8A80)] {
            let vw = cv.ancho(&v, 28.0 * s, true);
            cv.texto(buf, w, h, margen, y, t, 28.0 * s, 0x9E9E9E, false);
            cv.texto(buf, w, h, wf - margen - vw, y, &v, 28.0 * s, c, true);
            y += 36.0 * s;
        }
        y += 4.0 * s;
    }
    cv.texto(buf, w, h, margen, y + 14.0 * s, "TOTAL", 40.0 * s, 0xFFFFFF, true);
    let tt = format!("Bs {}", bs(total));
    let tw = cv.ancho(&tt, 78.0 * s, true);
    cv.texto(buf, w, h, wf - margen - tw, y - 4.0 * s, &tt, 78.0 * s, 0xFFD54F, true);
    if !estado.is_empty() {
        cv.texto(buf, w, h, margen, h as f32 - 28.0 * s, estado, 20.0 * s, 0xFF5252, true);
    }
}

// -------------------------------------------------------------- selección
struct Pantalla {
    etiqueta: String,
}

fn boton_rect(i: usize, w: usize, s: f32) -> (f32, f32, f32, f32) {
    (30.0 * s, 150.0 * s + i as f32 * 72.0 * s, w as f32 - 60.0 * s, 60.0 * s)
}

fn dibujar_seleccion(cv: &mut Canvas, buf: &mut [u32], w: usize, h: usize, s: f32, pantallas: &[Pantalla], hover: Option<usize>, aviso: &str) {
    buf.fill(0x1e1e1e);
    cv.texto(buf, w, h, 30.0 * s, 24.0 * s, "Pantalla de cocina", 34.0 * s, 0xFFFFFF, true);
    cv.texto(buf, w, h, 30.0 * s, 80.0 * s, "¿En qué pantalla mostrar las comandas?  (clic o tecla 1-9)", 20.0 * s, 0xB0B0B0, false);
    for (i, p) in pantallas.iter().enumerate() {
        let (x, y, bw, bh) = boton_rect(i, w, s);
        rect(buf, w, h, x, y, bw, bh, if hover == Some(i) { 0x3b78d8 } else { 0x2d5fa8 });
        cv.texto(buf, w, h, x + 20.0 * s, y + 13.0 * s, &p.etiqueta, 28.0 * s, 0xFFFFFF, true);
    }
    if !aviso.is_empty() {
        cv.texto(buf, w, h, 30.0 * s, h as f32 - 70.0 * s, aviso, 20.0 * s, 0xFF5252, false);
    }
    cv.texto(buf, w, h, 30.0 * s, h as f32 - 36.0 * s, "Esc: salir", 18.0 * s, 0x777777, false);
}

// -------------------------------------------------------------------- app
#[derive(PartialEq)]
enum Modo {
    Seleccion,
    Comandas,
}

struct App {
    cfg: Config,
    proxy: EventLoopProxy<UserEvent>,
    window: Option<Arc<Window>>,
    context: Option<softbuffer::Context<Arc<Window>>>,
    surface: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    canvas: Canvas,
    modo: Modo,
    monitores: Vec<MonitorHandle>,
    etiquetas: Vec<Pantalla>,
    mouse: (f64, f64),
    pedidos: Vec<Pedido>,
    mostrada: Option<Mostrada>,
    recibido: Instant,
    estado: String,
    vistos: HashSet<i64>,
    inicializado: bool,
}

impl App {
    fn escala(&self) -> f32 {
        self.window.as_ref().map(|w| w.scale_factor() as f32).unwrap_or(1.0)
    }

    fn refrescar_monitores(&mut self) {
        let Some(win) = &self.window else { return };
        self.monitores = win.available_monitors().collect();
        let primario = win.primary_monitor();
        self.etiquetas = self
            .monitores
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let (sz, pos) = (m.size(), m.position());
                Pantalla {
                    etiqueta: format!(
                        "{}   {}x{}   en ({}, {}){}",
                        i + 1, sz.width, sz.height, pos.x, pos.y,
                        if Some(m) == primario.as_ref() { "   ·   principal" } else { "" }
                    ),
                }
            })
            .collect();
    }

    fn elegir(&mut self, i: usize) {
        let (Some(win), Some(m)) = (self.window.clone(), self.monitores.get(i).cloned()) else { return };
        self.cfg.pantalla = Some(i + 1);
        guardar_config(&self.cfg);
        win.set_decorations(false);
        win.set_fullscreen(Some(Fullscreen::Borderless(Some(m))));
        win.set_cursor_visible(false);
        self.modo = Modo::Comandas;
        win.request_redraw();
    }

    fn volver_a_seleccion(&mut self) {
        let Some(win) = self.window.clone() else { return };
        win.set_fullscreen(None);
        win.set_decorations(true);
        win.set_cursor_visible(true);
        let _ = win.request_inner_size(LogicalSize::new(640.0, 480.0));
        self.refrescar_monitores();
        self.modo = Modo::Seleccion;
        win.request_redraw();
    }

    fn boton_bajo_mouse(&self) -> Option<usize> {
        let s = self.escala();
        let w = self.window.as_ref()?.inner_size().width as usize;
        (0..self.etiquetas.len()).find(|&i| {
            let (x, y, bw, bh) = boton_rect(i, w, s);
            let (mx, my) = (self.mouse.0 as f32, self.mouse.1 as f32);
            mx >= x && mx <= x + bw && my >= y && my <= y + bh
        })
    }

    fn pintar(&mut self) {
        let (Some(win), Some(surface)) = (&self.window, &mut self.surface) else { return };
        let sz = win.inner_size();
        let (Some(nw), Some(nh)) = (NonZeroU32::new(sz.width), NonZeroU32::new(sz.height)) else { return };
        if surface.resize(nw, nh).is_err() {
            return;
        }
        let Ok(mut buffer) = surface.buffer_mut() else { return };
        let (w, h) = (sz.width as usize, sz.height as usize);
        match self.modo {
            Modo::Comandas if self.mostrada.is_some() => {
                dibujar_mostrada(&mut self.canvas, &mut buffer, w, h, self.mostrada.as_ref().unwrap(), &self.estado)
            }
            Modo::Comandas => dibujar_comandas(&mut self.canvas, &mut buffer, w, h, &self.pedidos, self.recibido, &self.estado),
            Modo::Seleccion => {
                let s = win.scale_factor() as f32;
                let aviso = if self.cfg.token.is_empty() {
                    format!("Falta el token. Edita: {}", config_path().display())
                } else {
                    self.estado.clone()
                };
                let hover = {
                    let _ = &aviso;
                    None::<usize>
                };
                let hover = hover.or_else(|| {
                    (0..self.etiquetas.len()).find(|&i| {
                        let (x, y, bw, bh) = boton_rect(i, w, s);
                        let (mx, my) = (self.mouse.0 as f32, self.mouse.1 as f32);
                        mx >= x && mx <= x + bw && my >= y && my <= y + bh
                    })
                });
                dibujar_seleccion(&mut self.canvas, &mut buffer, w, h, s, &self.etiquetas, hover, &aviso);
            }
        }
        let _ = buffer.present();
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("Pantalla de cocina")
            .with_inner_size(LogicalSize::new(640.0, 480.0));
        let win = Arc::new(el.create_window(attrs).expect("no se pudo crear la ventana"));
        let ctx = softbuffer::Context::new(win.clone()).expect("contexto gráfico");
        self.surface = Some(softbuffer::Surface::new(&ctx, win.clone()).expect("superficie"));
        self.context = Some(ctx);
        self.window = Some(win);
        self.refrescar_monitores();
        if let Some(n) = self.cfg.pantalla {
            if n >= 1 && n <= self.monitores.len() {
                self.elegir(n - 1);
            }
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, ev: UserEvent) {
        let UserEvent::Datos(r) = ev;
        match r {
            Ok(d) => {
                let p = d.pedidos;
                let nueva = p.iter().any(|x| x.pendiente && !self.vistos.contains(&x.id));
                // Suena al aparecer una comanda mostrada o cuando cambia por otra cuenta.
                let nueva_mostrada = match (&d.mostrada, &self.mostrada) {
                    (Some(_), None) => true,
                    (Some(a), Some(b)) => a.orden_id != b.orden_id,
                    _ => false,
                };
                if (nueva || nueva_mostrada) && self.inicializado {
                    alarma();
                }
                self.vistos.extend(p.iter().map(|x| x.id));
                self.inicializado = true;
                self.mostrada = d.mostrada;
                self.pedidos = p;
                self.recibido = Instant::now();
                self.estado.clear();
            }
            Err(e) => self.estado = e,
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::RedrawRequested => self.pintar(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = (position.x, position.y);
                if self.modo == Modo::Seleccion {
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                if self.modo == Modo::Seleccion {
                    if let Some(i) = self.boton_bajo_mouse() {
                        self.elegir(i);
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => match &event.logical_key {
                Key::Named(NamedKey::Escape) => el.exit(),
                Key::Character(c) => {
                    let c = c.to_lowercase();
                    if c == "m" && self.modo == Modo::Comandas {
                        self.volver_a_seleccion();
                    } else if self.modo == Modo::Seleccion {
                        if let Ok(n) = c.parse::<usize>() {
                            if n >= 1 && n <= self.monitores.len() {
                                self.elegir(n - 1);
                            }
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

fn main() {
    let cfg = cargar_config();
    let event_loop = EventLoop::<UserEvent>::with_user_event().build().expect("event loop");
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    if !cfg.token.is_empty() {
        let (u, t, p) = (cfg.url.clone(), cfg.token.clone(), proxy.clone());
        std::thread::spawn(move || trabajador(u, t, p));
    }
    let mut app = App {
        cfg,
        proxy,
        window: None,
        context: None,
        surface: None,
        canvas: Canvas::nuevo(),
        modo: Modo::Seleccion,
        monitores: Vec::new(),
        etiquetas: Vec::new(),
        mouse: (0.0, 0.0),
        pedidos: Vec::new(),
        mostrada: None,
        recibido: Instant::now(),
        estado: String::new(),
        vistos: HashSet::new(),
        inicializado: false,
    };
    let _ = &app.proxy;
    event_loop.run_app(&mut app).expect("loop");
}
