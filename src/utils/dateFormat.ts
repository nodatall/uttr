const formatters = new Map<
  string,
  {
    date: Intl.DateTimeFormat;
    time: Intl.DateTimeFormat;
  }
>();

/** Format a Unix timestamp in seconds using the app language and local clock. */
export const formatDateTime = (timestamp: string, locale: string): string => {
  const date = new Date(parseInt(timestamp, 10) * 1000);
  if (isNaN(date.getTime())) return timestamp;

  try {
    let formatter = formatters.get(locale);
    if (!formatter) {
      formatter = {
        date: new Intl.DateTimeFormat(locale, {
          month: "2-digit",
          day: "2-digit",
          year: "numeric",
        }),
        time: new Intl.DateTimeFormat(locale, {
          hour: "numeric",
          minute: "2-digit",
        }),
      };
      formatters.set(locale, formatter);
    }
    return `${formatter.date.format(date)} ${formatter.time.format(date)}`;
  } catch {
    return timestamp;
  }
};
