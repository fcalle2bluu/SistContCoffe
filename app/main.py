from contextlib import asynccontextmanager
from pathlib import Path

from dotenv import load_dotenv

load_dotenv()

from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse, RedirectResponse
from fastapi.staticfiles import StaticFiles

from app.db import close_pool, init_pool, pool
from app.deps import RedirectTo
from app.informe import router as informe_router
from app.routers import (
    asistencia,
    auth,
    bitacora,
    clientes,
    cocina,
    contabilidad,
    dashboard_api,
    estadisticas,
    insumos,
    inventario_peps,
    mesas,
    pos,
    productos,
    turnos,
    turnos_api,
    usuarios,
    ventas,
)

BASE_DIR = Path(__file__).resolve().parent


@asynccontextmanager
async def lifespan(app: FastAPI):
    await init_pool()
    yield
    await close_pool()


app = FastAPI(lifespan=lifespan)
app.mount("/static", StaticFiles(directory=BASE_DIR / "static"), name="static")


@app.middleware("http")
async def _no_cache_dashboard(request: Request, call_next):
    """Evita que el navegador guarde en caché las páginas del dashboard/POS.
    Sin esto, al apretar "atrás" después de una acción que cambia el estado
    (p. ej. cerrar turno) el navegador puede mostrar la página vieja desde su
    caché en vez de pedirla de nuevo, dejando ver datos que ya no son
    válidos."""
    response = await call_next(request)
    if request.method == "GET" and request.url.path.startswith(("/dashboard", "/pos")):
        response.headers["Cache-Control"] = "no-store, no-cache, must-revalidate"
        response.headers["Pragma"] = "no-cache"
    return response


@app.api_route("/health", methods=["GET", "HEAD"], include_in_schema=False)
async def health():
    """Para UptimeRobot: lo visita cada 5 min y así Render (plan gratuito) no
    duerme la instancia. Acepta HEAD porque algunos monitores lo usan (la
    raíz "/" responde 405 a HEAD). También comprueba la conexión a la DB."""
    try:
        async with pool().acquire() as conn:
            await conn.fetchval("SELECT 1")
    except Exception:
        return JSONResponse({"status": "error", "db": "sin conexión"}, status_code=503)
    return {"status": "ok", "db": "ok"}


@app.exception_handler(RedirectTo)
async def _redirect_to(request: Request, exc: RedirectTo):
    return RedirectResponse(exc.path, status_code=303)


app.include_router(auth.router)
app.include_router(ventas.router)
app.include_router(mesas.router)
app.include_router(cocina.router)
app.include_router(cocina.router_api)
app.include_router(asistencia.router)
app.include_router(insumos.router)
app.include_router(insumos.router_api)
app.include_router(inventario_peps.router)
app.include_router(clientes.router)
app.include_router(productos.router)
app.include_router(contabilidad.router)
app.include_router(informe_router)
app.include_router(bitacora.router)
app.include_router(turnos.router)
app.include_router(turnos_api.router)
app.include_router(usuarios.router)
app.include_router(estadisticas.router)
app.include_router(dashboard_api.router)
app.include_router(pos.router)
