// The only top-level binding is an `export default` class.
export default class Store {
  private static inst: Store | null = null;
  static get(): Store { if (!Store.inst) Store.inst = new Store(); return Store.inst; }
}
