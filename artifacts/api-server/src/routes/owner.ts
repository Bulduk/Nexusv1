/**
 * /api/owner/* — OWNER role only. F7 Owner Dashboard.
 * MRR, users, audit log, kill-all, usage analytics, Rust status.
 */
import { Router, type IRouter, type Request, type Response } from "express";
import { db } from "../lib/db";
import { logger } from "../lib/logger";
import { closeAllPositions } from "../lib/ledger";
import { loadRiskProfile, saveRiskProfile } from "../lib/risk";

const router: IRouter = Router();

// ─── Guard: OWNER only ────────────────────────────────────────────────────────
function ownerGuard(req: Request, res: Response, next: () => void) {
  const user = (req as any).user;
  if (!user || user.role !== "OWNER") {
    res.status(403).json({ error: "owner_only" });
    return;
  }
  next();
}
router.use(ownerGuard as any);

// ─── GET /api/owner/users ─────────────────────────────────────────────────────
router.get("/users", async (req, res) => {
  try {
    const page   = Math.max(1, parseInt(String(req.query.page  ?? 1)));
    const limit  = Math.min(100, parseInt(String(req.query.limit ?? 50)));
    const search = String(req.query.search ?? "").trim();
    const offset = (page - 1) * limit;

    const users = await db.execute<{
      id: string; clerk_user_id: string; email: string; full_name: string | null;
      role: string; plan: string; plan_status: string; is_active: boolean;
      last_seen_at: string | null; created_at: string;
    }>(
      search
        ? `SELECT id, clerk_user_id, email, full_name, role, plan, plan_status, is_active, last_seen_at, created_at
           FROM users WHERE email ILIKE $1 OR full_name ILIKE $1
           ORDER BY created_at DESC LIMIT $2 OFFSET $3`
        : `SELECT id, clerk_user_id, email, full_name, role, plan, plan_status, is_active, last_seen_at, created_at
           FROM users ORDER BY created_at DESC LIMIT $1 OFFSET $2`,
      search ? [`%${search}%`, limit, offset] : [limit, offset]
    );

    const [{ count }] = await db.execute<{ count: string }>(
      search
        ? `SELECT COUNT(*)::text AS count FROM users WHERE email ILIKE $1 OR full_name ILIKE $1`
        : `SELECT COUNT(*)::text AS count FROM users`,
      search ? [`%${search}%`] : []
    ) as any[];

    // Signal usage per user from usage_meters
    const userIds = users.map((u: any) => u.id);
    let usage: Record<string, number> = {};
    if (userIds.length > 0) {
      const rows = await db.execute<{ user_id: string; total: string }>(
        `SELECT user_id, SUM(value)::text AS total FROM usage_meters WHERE user_id = ANY($1) AND metric='signals_generated' GROUP BY user_id`,
        [userIds]
      ) as any[];
      for (const r of rows) usage[r.user_id] = parseInt(r.total);
    }

    res.json({
      users: users.map((u: any) => ({ ...u, signal_count: usage[u.id] ?? 0 })),
      pagination: { page, limit, total: parseInt(count), pages: Math.ceil(parseInt(count) / limit) },
    });
  } catch (err) {
    logger.error({ err }, "owner_users_error");
    res.status(500).json({ error: "db_error" });
  }
});

// ─── GET /api/owner/mrr ───────────────────────────────────────────────────────
router.get("/mrr", async (req, res) => {
  try {
    // Active subscriptions by plan
    const plans = await db.execute<{ plan: string; count: string }>(
      `SELECT plan, COUNT(*)::text AS count FROM users
       WHERE plan != 'FREE' AND plan_status IN ('active','trialing') AND is_active = true
       GROUP BY plan`
    ) as any[];

    const PRICES: Record<string, number> = { PRO: 49, ELITE: 149, ENTERPRISE: 999 };
    let mrr = 0;
    const breakdown: Record<string, { count: number; mrr: number }> = {};
    for (const row of plans) {
      const price = PRICES[row.plan] ?? 0;
      const count = parseInt(row.count);
      mrr += price * count;
      breakdown[row.plan] = { count, mrr: price * count };
    }

    // Trials
    const [{ trials }] = await db.execute<{ trials: string }>(
      `SELECT COUNT(*)::text AS trials FROM users WHERE plan = 'FREE' AND plan_status = 'trialing' AND is_active = true`
    ) as any[];

    // Total users
    const [{ total }] = await db.execute<{ total: string }>(
      `SELECT COUNT(*)::text AS total FROM users WHERE is_active = true`
    ) as any[];

    res.json({ mrr, breakdown, trials: parseInt(trials), total_users: parseInt(total), currency: "USD" });
  } catch (err) {
    logger.error({ err }, "owner_mrr_error");
    res.status(500).json({ error: "db_error" });
  }
});

// ─── GET /api/owner/audit-log ─────────────────────────────────────────────────
router.get("/audit-log", async (req, res) => {
  try {
    const page   = Math.max(1, parseInt(String(req.query.page  ?? 1)));
    const limit  = Math.min(200, parseInt(String(req.query.limit ?? 50)));
    const userId = String(req.query.user_id ?? "").trim() || null;
    const action = String(req.query.action  ?? "").trim() || null;
    const offset = (page - 1) * limit;

    const conditions: string[] = [];
    const params: unknown[] = [];
    let i = 1;
    if (userId) { conditions.push(`user_id = $${i++}`); params.push(userId); }
    if (action) { conditions.push(`action ILIKE $${i++}`); params.push(`%${action}%`); }
    const where = conditions.length ? `WHERE ${conditions.join(" AND ")}` : "";

    params.push(limit, offset);
    const rows = await db.execute(
      `SELECT id, user_id, action, detail, ip_address, created_at
       FROM audit_logs ${where}
       ORDER BY created_at DESC LIMIT $${i} OFFSET $${i+1}`,
      params
    );

    const [{ count }] = await db.execute<{ count: string }>(
      `SELECT COUNT(*)::text AS count FROM audit_logs ${where}`,
      params.slice(0, -2)
    ) as any[];

    res.json({
      entries: rows,
      pagination: { page, limit, total: parseInt(count), pages: Math.ceil(parseInt(count) / limit) },
    });
  } catch (err) {
    logger.error({ err }, "owner_audit_error");
    res.status(500).json({ error: "db_error" });
  }
});

// ─── POST /api/owner/kill-all ─────────────────────────────────────────────────
router.post("/kill-all", async (req, res) => {
  try {
    // 1. Flip kill_switch on risk profile
    const profile = loadRiskProfile();
    profile.killSwitch = true;
    saveRiskProfile(profile);

    // 2. Close all open positions in ledger
    const closed = await closeAllPositions("owner_kill_all");

    // 3. Audit log
    await db.execute(
      `INSERT INTO audit_logs (user_id, action, detail) VALUES ($1, $2, $3)`,
      [(req as any).user?.id ?? "owner", "OWNER_KILL_ALL", `Closed ${closed} positions, kill_switch=true`]
    );

    logger.warn({ closed }, "owner_kill_all");
    res.json({ ok: true, positions_closed: closed, kill_switch: true });
  } catch (err) {
    logger.error({ err }, "owner_kill_all_error");
    res.status(500).json({ error: "kill_failed" });
  }
});

// ─── GET /api/owner/usage ─────────────────────────────────────────────────────
router.get("/usage", async (req, res) => {
  try {
    const rows = await db.execute<{ metric: string; total: string; users: string }>(
      `SELECT metric, SUM(value)::text AS total, COUNT(DISTINCT user_id)::text AS users
       FROM usage_meters GROUP BY metric ORDER BY metric`
    ) as any[];

    // Ledger stats
    const [{ trades }] = await db.execute<{ trades: string }>(
      `SELECT COUNT(*)::text AS trades FROM ledger WHERE type = 'order_filled'`
    ) as any[];

    const [{ win_rate }] = await db.execute<{ win_rate: string }>(
      `SELECT ROUND(AVG(CASE WHEN (data->>'pnl')::numeric > 0 THEN 1.0 ELSE 0.0 END) * 100, 1)::text AS win_rate
       FROM ledger WHERE type = 'position_closed' AND data->>'pnl' IS NOT NULL`
    ) as any[];

    res.json({
      usage_meters: rows.reduce((acc: any, r: any) => {
        acc[r.metric] = { total: parseInt(r.total), users: parseInt(r.users) };
        return acc;
      }, {}),
      total_trades: parseInt(trades),
      win_rate_pct: parseFloat(win_rate ?? "0"),
    });
  } catch (err) {
    logger.error({ err }, "owner_usage_error");
    res.status(500).json({ error: "db_error" });
  }
});

// ─── GET /api/owner/rust-status ──────────────────────────────────────────────
router.get("/rust-status", async (_req, res) => {
  const rustUrl = process.env.INDICATORS_RS_URL ?? "http://indicators-rs:8090";
  try {
    const ctrl = new AbortController();
    const to = setTimeout(() => ctrl.abort(), 2000);
    const r = await fetch(`${rustUrl}/health`, { signal: ctrl.signal });
    clearTimeout(to);
    const body = await r.json() as any;
    res.json({ ok: true, ...body });
  } catch {
    res.json({ ok: false, url: rustUrl, error: "unreachable" });
  }
});

// ─── POST /api/owner/user/:id/plan ────────────────────────────────────────────
router.post("/user/:id/plan", async (req, res) => {
  const { id } = req.params;
  const { plan, role } = req.body as { plan?: string; role?: string };
  try {
    const updates: string[] = [];
    const params: unknown[] = [];
    let i = 1;
    if (plan) { updates.push(`plan = $${i++}`); params.push(plan); }
    if (role) { updates.push(`role = $${i++}`); params.push(role); }
    if (!updates.length) { res.status(400).json({ error: "nothing_to_update" }); return; }
    params.push(id);
    await db.execute(`UPDATE users SET ${updates.join(", ")}, updated_at = NOW() WHERE id = $${i}`, params);
    logger.info({ id, plan, role }, "owner_user_plan_update");
    res.json({ ok: true });
  } catch (err) {
    logger.error({ err }, "owner_user_plan_error");
    res.status(500).json({ error: "db_error" });
  }
});

export default router;
