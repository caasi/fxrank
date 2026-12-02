import { useRef, useEffect } from 'react';
function p1_param_reassign(p: any) { p = 1; return p; }
function p2_arguments() { arguments[0] = 1; }
export function Comp() {
  const r = useRef(0);
  useEffect(() => { const r = { current: 0 }; r.current = 1; });
  useEffect(() => { r.current = 2; });
  return <div />;
}
