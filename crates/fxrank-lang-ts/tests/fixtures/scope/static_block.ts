// A static block is walked with its unit, so its locals are locals of the unit.
function sb_in_fn() { class K { static { const l: any[] = []; l.push(1); } } return K; }
export class Reg { static items = new Map(); static { const seed: any[] = []; seed.push(1); Reg.items.set("a", seed); } }
