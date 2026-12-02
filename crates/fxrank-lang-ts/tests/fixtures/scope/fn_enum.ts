// An enum or namespace declared in a function is a local of the function.
// `tsc` rejects the `namespace` in a function (TS1235); swc parses it, so the line stays.
function en_in_fn() { enum E { A } (E as any).B = 2; namespace N { export let v = 1; } (N as any).v = 2; }
enum TopE { A }
namespace TopN { export let v = 1; }
(TopE as any).B = 2;
(TopN as any).v = 2;
