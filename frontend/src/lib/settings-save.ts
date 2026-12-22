// TanStack retains variables even after settlement. Consume the snapshot once,
// before starting the request, so neither outcome keeps the form values alive.
export function submission<T>(input: T) {
  let values: T | undefined = input;
  return {
    take() {
      if (values === undefined) throw new Error("Submission already used");
      const snapshot = values;
      values = undefined;
      return snapshot;
    },
  };
}

export function settingsSave<T, R>(save: (values: T) => Promise<R>) {
  return {
    gcTime: 0,
    retry: false,
    networkMode: "always" as const,
    mutationFn: (input: ReturnType<typeof submission<T>>) => save(input.take()),
  };
}
