import { type ReactNode, useMemo, useState } from "react";
import { useNavigate, useParams } from "react-router-dom";
import { api } from "../api/client";
import { useLoad } from "../api/hooks";
import { useAuth } from "../auth/AuthProvider";
import {
  Badge,
  Chips,
  ErrorBanner,
  Loading,
  PublicTitle,
  TemplateTags,
  Toast,
  engineLabel,
  templateTitle,
} from "../components/ui";
import { fmtCap } from "../chart/showcase";
import { useNarrow } from "../chart/useWidth";
import { BackLink, Facts, Sea } from "../components/Sea";
import { exchangeLabel } from "../data/exchange";
import { SELF_BUILT, isPbtbEngine } from "../data/runtime";
import { type OverlayTemplate, engineLine, isRetired, staticData } from "../data/static";
import { useLang, useT } from "../i18n/locale";
import { ConfigChart } from "./ConfigChart";
import { recordsOf } from "../data/family";
import { ApplyDialog, AudienceDialog } from "./TemplateDialogs";
import { TemplateRecord } from "./TemplateFamily";
import { fmtGain, fmtMetric, metricRows, tierOf, tradedLabels, wipedOut } from "./metrics";

export function ConfigDetail() {
  const { name = "" } = useParams();
  const t = useT();
  const { lang } = useLang();
  const narrow = useNarrow();
  const { session } = useAuth();
  const navigate = useNavigate();
  // A template the public snapshot holds no backtest of may have one the API
  // serves to the accounts offered it.
  const { data, error, loading, reload } = useLoad(
    async () => (await staticData.template(name)) ?? (session ? api.backtest(name) : null),
    `template:${session ? "own" : "public"}:${name}`,
  );
  const me = useLoad(() => (session ? api.me() : Promise.resolve(null)), session ? "me" : "me:none");
  const operator = me.data?.role === "operator";
  // The operator reads the audience live, so the switch below shows its result
  // at once; everyone else reads the public overlay the switch rewrites, and
  // the published backtest's own mark while there is none.
  const live = useLoad(
    () => (operator ? api.listTemplates() : Promise.resolve(null)),
    operator ? "templates:live" : "templates:live:none",
  );
  const overlay = useLoad(
    () => (operator ? Promise.resolve(null) : staticData.templatesOverlay()),
    operator ? "templates:published:none" : "templates:published",
  );
  const liveEntry = live.data?.templates.find((tpl) => tpl.name === name);
  const liveAudience = liveEntry?.audience;
  // A template the snapshot holds no backtest of, described by the API (the
  // operator) or the overlay (everyone else, published templates alone).
  const stub: OverlayTemplate | null =
    data || loading
      ? null
      : liveEntry
        ? {
            name,
            title: liveEntry.title,
            title_zh: liveEntry.title_zh ?? null,
            engine: liveEntry.engine ?? null,
            exchange: liveEntry.exchange,
          }
        : ((overlay.data?.published.has(name) && overlay.data.templates.find((tpl) => tpl.name === name)) ||
          null);
  const settled = (!session || !me.loading) && (operator ? !live.loading : !overlay.loading);
  // A retired template is applied by the operator's account alone; the page
  // shows everyone the backtest and offers the apply to no one else.
  const retired = liveAudience
    ? liveAudience === "operator"
    : data
      ? isRetired(data, overlay.data?.published ?? null)
      : false;
  const canApply = !retired || operator;
  const [applying, setApplying] = useState(false);
  const [switching, setSwitching] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  const sides = data ? Array.from(new Set(data.strategies.map((s) => s.side))) : [];
  // Metric labels are keyed by passivbot's metric key; a key the catalog does
  // not know is shown as it comes out of analysis.json.
  const metricLabels: Record<string, string> = t.configs.metric;
  const styleNames: Record<string, string> = t.configs.style;
  // One row is the template's own run again; the table is worth showing from two.
  const hasProfile = (data?.capital_profile?.rows.length ?? 0) > 1;
  const worstOverCapital = Math.max(...(data?.capital_profile?.rows ?? []).map((r) => r.drawdown_worst ?? 0));

  const shown = data ?? stub;
  const fleet = useLoad(
    async () => (operator ? (await api.overview()).bots : []),
    operator ? "bots:config" : "bots:config:none",
  );
  const records = useMemo(() => recordsOf(live.data?.templates ?? []), [live.data]);
  const record = liveEntry?.internal && <TemplateRecord key={name} tpl={liveEntry} records={records} bots={fleet.data ?? []} onSaved={live.reload} />;

  // The self-built engine's templates are the operator's own, kept rather than retired.
  const inHouse = isPbtbEngine(shown?.engine);
  const named = { ...(shown ?? { name }), label: liveEntry?.internal?.label };
  const title = (badges: ReactNode) => (
    <div className="title">
      <BackLink to={inHouse ? `/configs?engine=${SELF_BUILT}` : "/configs"} label={t.configs.detail.back} />
      <div>
        <h1>{templateTitle(named, lang)}</h1>
        <PublicTitle tpl={named} />
      </div>
      {badges}
      {retired && <Badge>{inHouse ? t.configs.internalBadge : t.configs.retiredBadge}</Badge>}
    </div>
  );
  const actions = (
    <div className="btn-row">
      {/* Only a template the API lists can be switched: an archived one is in no catalogue. */}
      {operator && liveAudience && (
        <button type="button" className="btn" onClick={() => setSwitching(true)}>
          {retired ? t.configs.audience.publish : t.configs.audience.retire}
        </button>
      )}
      {canApply && (
        <button type="button" className="btn primary" onClick={() => (session ? setApplying(true) : navigate("/"))}>
          {t.configs.detail.applyCta}
        </button>
      )}
    </div>
  );
  const messages = (
    <>
      <ErrorBanner error={fleet.error} onRetry={fleet.reload} />
      <ErrorBanner error={error} onRetry={reload} />
      {notice && <Toast text={notice} onClose={() => setNotice(null)} />}
    </>
  );

  return (
    <>
      {data && (
        <ConfigChart
          key={data.name}
          template={data}
          title={title(
            <>
              <TemplateTags tpl={data} />
              {wipedOut(data.metrics) && <Badge>{t.configs.liquidatedBadge}</Badge>}
            </>,
          )}
        >
          {messages}
          <div className="facts-row">
            <Facts
              items={[
                {
                  k: t.configs.list.maxDd,
                  v: fmtMetric("drawdown_worst", data.metrics.drawdown_worst),
                  note:
                    hasProfile && t.configs.list.worstDd(fmtMetric("drawdown_worst", worstOverCapital)),
                },
                { k: t.configs.metric.sharpe_ratio, v: fmtMetric("sharpe_ratio", data.metrics.sharpe_ratio) },
                { k: t.configs.detail.minCapital, v: fmtCap(data.starting_balance ?? 0) },
                {
                  k: t.configs.metric.position_held_hours_mean,
                  v: fmtMetric("position_held_hours_mean", data.metrics.position_held_hours_mean),
                },
              ]}
            />
            {actions}
          </div>
          <div className="hint">
            <span className="mono">{data.name}</span> ·{" "}
            {t.configs.detail.lead(exchangeLabel(data.exchange), data.start, data.end, data.coins.length)}
            {wipedOut(data.metrics) && ` · ${t.configs.detail.liquidatedNote}`}
            {retired && !inHouse && ` · ${t.configs.detail.retiredNote}`}
            {data.candle_minutes != null && data.candle_minutes > 1 && (
              <div>
                {t.configs.detail.candleNote(data.candle_minutes / 60)}
                {data.exchange === "hyperliquid" && ` ${t.configs.detail.copyNote}`}
              </div>
            )}
            {data.copied_from && data.profile && data.metrics.drawdown_worst != null && (
              <div>
                {t.configs.detail.tierNote(
                  t.configs.tiers[data.profile] ?? data.profile,
                  data.copied_from,
                  t.configs.tiers[tierOf(data.metrics.drawdown_worst)] ?? tierOf(data.metrics.drawdown_worst),
                )}
              </div>
            )}
          </div>
          {record}
          <div className="two-col">
            <div className="stack">
              <section>
                <h2>{t.configs.detail.aboutTitle}</h2>
                <div className="desc">{data.description || t.configs.detail.noDescription}</div>
              </section>
              <section>
                <h2>{t.configs.detail.setupTitle}</h2>
                <div className="kv">
                  <div className="k">{t.configs.detail.sides}</div>
                  <div>{sides.join(", ") || "—"}</div>
                  <div className="k">{t.configs.detail.coins}</div>
                  <div>
                    <Chips items={data.coins} />
                  </div>
                  <div className="k">{t.configs.detail.positions}</div>
                  <div>
                    {data.positions ? t.configs.positions[data.positions] : "—"}
                    {data.positions && <div className="hint">{t.configs.detail.positionsHint[data.positions]}</div>}
                  </div>
                  <div className="k">{t.configs.detail.style}</div>
                  <div>{data.style ? (styleNames[data.style] ?? data.style) : "—"}</div>
                  <div className="k">{t.configs.detail.generation}</div>
                  <div>{data.generation != null ? t.configs.generation(data.generation) : "—"}</div>
                  <div className="k">{t.configs.detail.engine}</div>
                  <div>{t.configs.detail.engineValue(engineLabel(data.engine))}</div>
                  <div className="k">{t.configs.detail.minCapital}</div>
                  <div>
                    {fmtCap(data.starting_balance ?? 0)}
                    <div className="hint">
                      {t.configs.detail.minCapitalHint}
                      {hasProfile && ` ${t.configs.detail.minCapitalProfileHint}`}
                    </div>
                  </div>
                </div>
              </section>
            </div>
            <section>
              <h2>{t.configs.detail.metricsTitle}</h2>
              {metricRows(data.metrics).map((r) => (
                <div key={r.key} className="metric-row">
                  <span className="muted">{metricLabels[r.key] ?? r.key}</span>
                  <span>{r.value}</span>
                </div>
              ))}
              <div className="hint" style={{ marginTop: 8 }}>
                {t.configs.detail.metricsHint}
              </div>
            </section>
          </div>
          {data.reference && data.reference.rows.length > 0 && (
            <section>
              <h2>{t.configs.reference.title}</h2>
              <p className="lede">{t.configs.reference.hint}</p>
              <div className="rows reference">
                <div className="th">
                  <div>{t.configs.reference.run}</div>
                  <div>{t.configs.metric.gain}</div>
                  <div>{t.configs.list.maxDd}</div>
                </div>
                {[
                  {
                    exchange: data.exchange,
                    candle_minutes: data.candle_minutes ?? 1,
                    gain: data.metrics.gain ?? null,
                    drawdown_worst: data.metrics.drawdown_worst ?? null,
                    own: true,
                  },
                  ...data.reference.rows.map((row) => ({ ...row, own: false })),
                ].map((row) => (
                  <div key={`${row.exchange}-${row.candle_minutes}`} className="tr">
                    <div>{t.configs.reference.label(row.exchange, row.candle_minutes, row.own)}</div>
                    <div>{fmtGain(row.gain ?? undefined, 1)}</div>
                    <div className="dd">{fmtMetric("drawdown_worst", row.drawdown_worst ?? undefined)}</div>
                  </div>
                ))}
              </div>
            </section>
          )}
          {hasProfile && data.capital_profile && (
            <section>
              <h2>{t.configs.profile.title}</h2>
              <p className="lede">{t.configs.profile.hint}</p>
              <div className="rows profile">
                <div className="th">
                  <div>{t.configs.profile.balance}</div>
                  <div>{t.configs.metric.gain}</div>
                  <div>{t.configs.list.maxDd}</div>
                  <div>{t.configs.profile.traded}</div>
                </div>
                {data.capital_profile.rows.map((row) => (
                  <div key={row.balance} className="tr">
                    <div>{fmtCap(row.balance)}</div>
                    <div className="fig">{fmtGain(row.gain ?? undefined, 0)}</div>
                    <div className="dd">{fmtMetric("drawdown_worst", row.drawdown_worst ?? undefined)}</div>
                    {/* No cap: the column is what the table is for, and a
                        coin behind a +N is one the reader cannot check. */}
                    <Chips items={tradedLabels(row.coins)} tight />
                  </div>
                ))}
              </div>
            </section>
          )}
        </ConfigChart>
      )}
      {stub && (
        <>
          <Sea
            height={narrow ? 340 : 360}
            zero={narrow ? 250 : 250}
            over={
              <div className="over">
                <div className="lead">
                  {title(
                    <>
                      {engineLine(stub.engine) && <Badge>{engineLine(stub.engine)}</Badge>}
                      <Badge>{t.configs.noBacktestBadge}</Badge>
                    </>,
                  )}
                  <div className="still">{retired ? t.configs.noBacktestYet : t.configs.noBacktestNote}</div>
                </div>
              </div>
            }
          />
          <div className="wrap">
            {messages}
            <div className="facts-row">
              <div className="hint">
                <span className="mono">{stub.name}</span> · {exchangeLabel(stub.exchange)}
                {retired && !inHouse && ` · ${t.configs.detail.retiredNote}`}
              </div>
              {actions}
            </div>
            {record}
          </div>
        </>
      )}
      {!shown && (
        <div className="wrap">
          {messages}
          {loading && <Loading what={t.configs.detail.template} />}
          {!loading && !error && settled && <div className="msg">{t.common.notFound}</div>}
        </div>
      )}
      {applying && shown && (
        <ApplyDialog
          template={named}
          onClose={() => setApplying(false)}
          onDone={(msg) => {
            setApplying(false);
            setNotice(msg);
          }}
        />
      )}
      {switching && shown && (
        <AudienceDialog
          template={named}
          retire={!retired}
          onClose={() => setSwitching(false)}
          onDone={(msg) => {
            setSwitching(false);
            setNotice(msg);
            live.reload();
          }}
        />
      )}
    </>
  );
}
