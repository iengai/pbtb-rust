import { useMemo, useState } from "react";
import { Link, useParams } from "react-router-dom";
import { useLoad } from "../api/hooks";
import { ChartCaption, ConfigStrip, CurveSea, useDay, useRangeLabel } from "../chart/ReturnSea";
import { DEFAULT_RANGE, fmtMinute, selectWindow } from "../chart/returnCurve";
import { asSeries } from "../chart/showcase";
import { useScrub } from "../chart/useReplay";
import { signed } from "../chart/water";
import { BackLink, Facts } from "../components/Sea";
import { Badge, ErrorBanner, Loading } from "../components/ui";
import { exchangeLabel } from "../data/exchange";
import { staticData } from "../data/static";
import { useT } from "../i18n/locale";

// One showcase bot's curve, from its public file: the owner's picture with the
// config periods, and no money figures because the public series carries none.
export function ShowcaseBot() {
  const { pid = "" } = useParams();
  const t = useT();
  const rangeLabel = useRangeLabel();
  const day = useDay();
  const [range, setRange] = useState(DEFAULT_RANGE);
  const scrub = useScrub();
  const { data, error, loading, reload } = useLoad(() => staticData.showcaseBot(pid), `showcase:${pid}`);
  const win = useMemo(() => (data ? selectWindow(asSeries(data), range) : null), [data, range]);
  const ok = win?.kind === "ok" ? win : null;

  if (!data) {
    return (
      <div className="wrap">
        <ErrorBanner error={error} onRetry={reload} />
        {loading && <Loading what={t.showcase.loadingBot} />}
        {!loading && !error && (
          <div className="msg">
            {t.showcase.notFound} <Link to="/p">{t.showcase.title}</Link>
          </div>
        )}
      </div>
    );
  }

  return (
    <>
      <CurveSea
        win={win}
        loading={false}
        paper={false}
        running
        range={range}
        onRange={setRange}
        scrub={scrub}
        title={
          <div className="title">
            <BackLink to="/p" label={t.common.backToShowcase} />
            <h1>{data.name}</h1>
            <Badge>{exchangeLabel(data.exchange)}</Badge>
          </div>
        }
      />
      {ok && <ConfigStrip win={ok} at={scrub.at} now={data.generated_at} going={Date.now() / 1000 - data.generated_at < 86400} />}
      <div className="wrap">
        <ErrorBanner error={error} onRetry={reload} />
        <div className="facts-row">
          {ok && (
            <Facts
              items={[
                { k: ok.paidSince != null ? t.returns.tile.returnSince(day(ok.paidSince)) : t.returns.tile.return(rangeLabel(ok.stats.label)), v: signed(ok.stats.ret) },
                { k: t.returns.tile.peak, v: signed(ok.stats.peak) },
                { k: t.bots.detail.maxDrawdownTile(rangeLabel(ok.stats.label)), v: signed(ok.stats.maxDrawdown) },
                { k: t.returns.tile.days, v: ok.stats.days },
              ]}
            />
          )}
          {data.public_url && (
            <a className="btn primary" href={data.public_url} target="_blank" rel="noopener noreferrer">
              {t.showcase.onExchange(exchangeLabel(data.exchange))} ↗
            </a>
          )}
        </div>
        <div className="note">
          {ok?.caption ? <ChartCaption caption={ok.caption} /> : t.showcase.updated(fmtMinute(data.generated_at))}
          <br />
          {t.showcase.disclaimer}
        </div>
      </div>
    </>
  );
}
