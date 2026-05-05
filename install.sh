#!/usr/bin/env bash
# ═══════════════════════════════════════════════════════════════════════════════
# NEXUS — VPS Kurulum Script
# Hetzner CX22 (Ubuntu 24.04) için optimize edildi — Frankfurt / Almanya
# Kullanım: curl -fsSL https://raw.githubusercontent.com/.../install.sh | bash
# ═══════════════════════════════════════════════════════════════════════════════
set -euo pipefail

NEXUS_DIR="/opt/nexus"
NEXUS_REPO="${NEXUS_REPO:-https://github.com/YOUR_ORG/nexus.git}"

echo ""
echo "╔══════════════════════════════════════════════╗"
echo "║       NEXUS O.S. — VPS Kurulum Sihirbazı     ║"
echo "║       v2.5 · Hetzner Frankfurt optimize       ║"
echo "╚══════════════════════════════════════════════╝"
echo ""

# ─── Root kontrolü ────────────────────────────────────────────────────────────
if [[ $EUID -ne 0 ]]; then
  echo "❌ Bu script root olarak çalıştırılmalı: sudo bash install.sh"
  exit 1
fi

# ─── Sistem güncellemesi ──────────────────────────────────────────────────────
echo "📦 [1/7] Sistem güncelleniyor..."
apt-get update -qq
apt-get install -y -qq curl wget git ufw ca-certificates gnupg lsb-release

# ─── Docker kurulumu ──────────────────────────────────────────────────────────
echo "🐳 [2/7] Docker kuruluyor..."
if ! command -v docker &>/dev/null; then
  curl -fsSL https://download.docker.com/linux/ubuntu/gpg | gpg --dearmor -o /usr/share/keyrings/docker.gpg
  echo "deb [arch=$(dpkg --print-architecture) signed-by=/usr/share/keyrings/docker.gpg] \
    https://download.docker.com/linux/ubuntu $(lsb_release -cs) stable" \
    > /etc/apt/sources.list.d/docker.list
  apt-get update -qq
  apt-get install -y -qq docker-ce docker-ce-cli containerd.io docker-compose-plugin
  systemctl enable --now docker
fi
echo "✅ Docker $(docker --version | cut -d' ' -f3)"

# ─── Firewall ─────────────────────────────────────────────────────────────────
echo "🔒 [3/7] Firewall ayarlanıyor..."
ufw --force reset
ufw default deny incoming
ufw default allow outgoing
ufw allow 22/tcp comment "SSH"
ufw allow 80/tcp comment "HTTP"
ufw allow 443/tcp comment "HTTPS"
ufw --force enable
echo "✅ UFW aktif"

# ─── Nexus klonlama ───────────────────────────────────────────────────────────
echo "📁 [4/7] Nexus klonlanıyor → $NEXUS_DIR"
if [[ -d "$NEXUS_DIR" ]]; then
  echo "⚠️  $NEXUS_DIR zaten mevcut, güncelleniyor..."
  cd "$NEXUS_DIR" && git pull --ff-only
else
  git clone "$NEXUS_REPO" "$NEXUS_DIR"
fi
cd "$NEXUS_DIR"

# ─── .env wizard ──────────────────────────────────────────────────────────────
echo ""
echo "🔑 [5/7] Ortam değişkenleri ayarlanıyor..."
if [[ ! -f .env ]]; then
  cat > .env << 'ENV_TEMPLATE'
# ─── Nexus .env ───────────────────────────────────────────────────────────────
# Düzenleme: nano /opt/nexus/.env

# Domain (Caddy otomatik SSL için)
DOMAIN=your-domain.com

# PostgreSQL
POSTGRES_PASSWORD=CHANGE_ME_STRONG_PASSWORD
POSTGRES_USER=nexus
POSTGRES_DB=nexus

# API
API_PORT=18080

# Clerk Auth (https://dashboard.clerk.com)
CLERK_SECRET_KEY=sk_live_...
CLERK_PUBLISHABLE_KEY=pk_live_...

# Anthropic
ANTHROPIC_API_KEY=sk-ant-...

# Vault şifreleme (openssl rand -base64 32)
VAULT_ENCRYPTION_KEY=CHANGE_ME_32_BYTE_BASE64

# Owner e-mail(ler) virgülle ayır
OWNER_EMAILS=you@yourdomain.com

# Stripe (opsiyonel)
STRIPE_SECRET_KEY=
STRIPE_WEBHOOK_SECRET=

# NOWPayments (opsiyonel)
NOWPAYMENTS_API_KEY=

# Self-hosted mod (Stripe devre dışı kalır)
SELF_HOSTED=false
ENV_TEMPLATE
  echo ""
  echo "⚠️  .env dosyası oluşturuldu: $NEXUS_DIR/.env"
  echo "    Lütfen aşağıdaki değerleri doldurun:"
  echo "    nano $NEXUS_DIR/.env"
  echo ""
  read -p "    .env düzenledikten sonra Enter'a basın..." _
fi

# ─── Build & Up ───────────────────────────────────────────────────────────────
echo ""
echo "🔨 [6/7] Docker image'lar build ediliyor (ilk seferde ~5dk sürer)..."
docker compose build --parallel

echo ""
echo "🚀 [7/7] Servisler başlatılıyor..."
docker compose up -d

echo ""
echo "✅ Durum kontrolü yapılıyor..."
sleep 15
docker compose ps

# ─── DB Migration ─────────────────────────────────────────────────────────────
echo ""
echo "🗄️  DB migration çalıştırılıyor..."
docker compose exec api sh -c "cd /app && pnpm --filter @workspace/db run db:migrate" 2>/dev/null || \
  echo "⚠️  Migration manuel çalıştırılmalı: docker compose exec api pnpm db:migrate"

# ─── Özet ─────────────────────────────────────────────────────────────────────
DOMAIN=$(grep '^DOMAIN=' "$NEXUS_DIR/.env" | cut -d= -f2)
echo ""
echo "╔══════════════════════════════════════════════════╗"
echo "║           🎉 NEXUS KURULUMU TAMAMLANDI            ║"
echo "╠══════════════════════════════════════════════════╣"
echo "║  Web:       https://${DOMAIN:-your-domain.com}"
echo "║  API:       https://${DOMAIN:-your-domain.com}/api"
echo "║  Rust:      http://localhost:8090/health"
echo "║  Loglar:    docker compose logs -f api"
echo "║  Yeniden:   cd $NEXUS_DIR && docker compose restart"
echo "╚══════════════════════════════════════════════════╝"
