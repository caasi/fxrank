// A declaration in a nested namespace body belongs to the unit
// that walks the body (here `<module>`), as a declaration in a class body does.
namespace Outer { namespace Inner { let w: any = {}; w.y = 1; } }
namespace Holder { class K {} (K as any).x = 1; }
