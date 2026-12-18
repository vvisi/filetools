import { lazy, memo, Suspense } from "react";

import Magnet from "@/components/react-bits/Magnet";

const Threads = lazy(() => import("@/components/react-bits/Threads"));

// Each plane uses the same projection, including the cut-outs in the glass.
const face = "M-89 -4 -7 -44 Q0 -47 7 -44 L89 -4 Q96 0 89 4 L7 44 Q0 47 -7 44 L-89 4 Q-96 0 -89 -4Z";
const rim = "M-92.5 0 Q-93 2 -89 4 L-7 44 Q0 47 7 44 L89 4 Q93 2 92.5 0 V10 Q93 12 89 14 L7 54 Q0 57 -7 54 L-89 14 Q-93 12 -92.5 10Z";
const tracks = [
  "M0 70H153L236 112H390", "M34 78H146L229 120H386", "M94 86H140L223 128H390",
  "M50 219L179 153H236L274 134H401", "M200 216L310 160H385L423 140",
  "M435 116L538 64H600L724 1", "M436 125L542 72H607L748 0", "M480 114H591L682 160H780",
  "M480 122H584L677 169H780", "M468 132H573L663 178H749", "M463 146L524 177H575L684 232",
];

export const TransferCore = memo(function TransferCore({ moving }: { moving: boolean }) {
  return <div className="core-visual" aria-hidden="true">
    <div className="core-threads"><Suspense fallback={null}>
      <Threads color={[0.16, 0.82, 1]} accentColor={[0.62, 0.34, 1]} lineCount={50} amplitude={1.14}
        distance={0.32} thickness={0.48} softness={0.75} split={0.09} taper={0.42} parting={0.33}
        brightness={1.6} speed={moving ? 0.66 : 0.26} enableMouseInteraction />
    </Suspense></div>
    <Magnet padding={38} magnetStrength={32} tilt={6} scale={1.025} maxOffset={8} wrapperClassName="core-field" innerClassName="core-scene">
    <svg viewBox="0 0 760 218" preserveAspectRatio="xMidYMid meet" fill="none">
      <defs>
        <linearGradient id="glass" x2=".8" y2="1"><stop stopColor="#99fcff"/><stop offset=".29" stopColor="#4fabff"/><stop offset=".64" stopColor="#555bfb"/><stop offset="1" stopColor="#bb8fff"/></linearGradient>
        <linearGradient id="glass-rim"><stop stopColor="#72eaff"/><stop offset=".035" stopColor="#139eff"/><stop offset=".46" stopColor="#1357cf"/><stop offset=".5" stopColor="#7bbaff"/><stop offset=".55" stopColor="#7134ed"/><stop offset=".9" stopColor="#5519db"/><stop offset="1" stopColor="#d18fff"/></linearGradient>
        <linearGradient id="edge"><stop stopColor="#54f5ff"/><stop offset=".43" stopColor="#e2ffff"/><stop offset="1" stopColor="#bb80ff"/></linearGradient>
        <linearGradient id="underlay" x2=".9" y2=".4"><stop stopColor="#1779c7"/><stop offset=".55" stopColor="#0a245b"/><stop offset="1" stopColor="#5733c6"/></linearGradient>
        <radialGradient id="pool"><stop stopColor="#7492ff" stopOpacity=".75"/><stop offset="1" stopColor="#186aff" stopOpacity="0"/></radialGradient>
        <pattern id="matrix" patternUnits="userSpaceOnUse" width="26" height="13"><path d="M0 0L26 13M0 13L26 0" stroke="#8bb8ff" strokeWidth=".55" opacity=".22"/></pattern>
        <filter id="bloom" x="-80%" y="-150%" width="260%" height="400%"><feGaussianBlur stdDeviation="5"/></filter>
        <g id="cell"><path fill="url(#glass-rim)" d="M-8 0V10L0 14 8 10V0Z"/><path fill="url(#glass)" stroke="#b3e3ff" strokeWidth=".6" d="M-8 0 0 -4 8 0 0 4Z"/></g>
      </defs>
      <ellipse fill="url(#pool)" cx="421" cy="133" rx="228" ry="88" />
      <g transform="translate(420 151)">
        {[1.18,1.39,1.66].map((s, i) => <path key={s} d={face} transform={"scale("+s+")"} stroke="url(#edge)" opacity={0.54 - i * 0.16} strokeDasharray={i === 2 ? "2 3" : "none"} />)}
      </g>
      {tracks.map((d, i) => <g key={d}>
        <path d={d} stroke="url(#edge)" opacity=".33" />
        <path d={d} stroke="url(#edge)" strokeWidth="2" pathLength="100" className="track-ray" style={{ animationDelay: -i * 0.73 + 's' }} />
      </g>)}
      {[[234,112],[153,70],[310,160],[606,72],[680,160],[275,134],[575,177],[544,72],[583,122]].map(([x,y]) => <g key={x}><circle cx={x} cy={y} r="6" fill="#88ceff" filter="url(#bloom)"/><circle cx={x} cy={y} r="2" fill="#c1faff"/></g>)}
      <g transform="translate(420 0)">
        {[137,110,83,55].map((y, i) => <g key={y} transform={"translate(0 "+y+")"}>
          <g className="core-plane" style={{ animationDelay: i * -0.32 + 's' }}>
            <path d={rim} fill="url(#glass-rim)" filter="url(#bloom)" />
            <path d={rim} fill="url(#glass-rim)" stroke="url(#edge)" strokeWidth=".9"/>
            <path d={face} fill={i === 3 ? "url(#glass)" : "url(#underlay)"} fillOpacity=".94" stroke="url(#edge)" strokeWidth="1.5"/>
            <path d={face} fill="url(#matrix)" transform="scale(.94)" stroke="url(#edge)" opacity=".6"/>
            <path d="M-80 11  -52 25M52 25 80 11" stroke="#fff" strokeLinecap="round" strokeWidth="1.4"/>
            <path d={face} transform="scale(.78)" fill="none" stroke="#c4eeff" opacity=".52"/>
            {i===3 && <g transform="matrix(1.4 -.68 1.4 .68 -34 0)" stroke="white" strokeWidth="2.8" strokeLinecap="round" strokeLinejoin="round"><path d="M1 7H23L17 1M23 17H1L7 23"/></g>}
          </g>
        </g>)}
      </g>
      {['translate(275 64)','translate(584 92) scale(1.35)','translate(563 39) scale(.65)','translate(250 167) scale(.6)','translate(486 179) scale(.72)'].map((pos,i) => <g transform={pos} key={pos}><use href="#cell" className="core-plane" style={{animationDelay: -i*1.1+'s'}} /></g>)}
    </svg>
    </Magnet>
  </div>;
});
