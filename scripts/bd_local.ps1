# BD local de pruebas (Postgres en Docker, copia de Supabase). Uso:
#   .\scripts\bd_local.ps1 up        crea/arranca el contenedor (puerto 5433)
#   .\scripts\bd_local.ps1 run       levanta la app contra la BD local (http://localhost:8001)
#   .\scripts\bd_local.ps1 reset     borra la BD local y la vuelve a copiar desde Supabase
#   .\scripts\bd_local.ps1 down      detiene el contenedor
param([Parameter(Mandatory)][ValidateSet('up','run','reset','down')][string]$cmd)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$local = 'postgresql://postgres:coffe@localhost:5433/coffe'
function Up {
  if (-not (docker ps -a --format '{{.Names}}' | Select-String -SimpleMatch 'coffe-pg')) {
    docker run -d --name coffe-pg -e POSTGRES_PASSWORD=coffe -e POSTGRES_DB=coffe -p 5433:5432 -v coffe_pgdata:/var/lib/postgresql/data postgres:17 | Out-Null
  } else { docker start coffe-pg | Out-Null }
  Start-Sleep 4
}
switch ($cmd) {
  'up' { Up; "BD local lista: $local" }
  'down' { docker stop coffe-pg }
  'run' { Up; $env:DATABASE_URL = $local; Set-Location $root
          & "$root\.venv\Scripts\python.exe" -m uvicorn app.main:app --reload --port 8001 }
  'reset' {
    Up
    # lee DATABASE_URL (Supabase) de .env, solo para leer (pg_dump)
    $remote = (Get-Content "$root\.env" | Where-Object { $_ -match '^DATABASE_URL=' }) -replace '^DATABASE_URL=',''
    $tmp = Join-Path $env:TEMP 'coffe_dump'; New-Item -ItemType Directory -Force $tmp | Out-Null
    docker run --rm -e U=$remote -v "${tmp}:/out" postgres:17 sh -c 'pg_dump "$U" --schema=public --no-owner --no-privileges --no-comments -f /out/dump.sql'
    docker exec coffe-pg psql -U postgres -d coffe -q -c 'DROP SCHEMA public CASCADE; CREATE SCHEMA public;'
    docker cp "$tmp\dump.sql" coffe-pg:/tmp/dump.sql
    docker exec coffe-pg psql -U postgres -d coffe -q -f /tmp/dump.sql
    Remove-Item -Recurse -Force $tmp
    "BD local recreada desde Supabase."
  }
}
