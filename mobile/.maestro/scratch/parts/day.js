// The day DAYS_AGO days back, as the calendar of the date sheet reads it out ("Tuesday, December 29").
const MONTHS = [
  'January', 'February', 'March', 'April', 'May', 'June',
  'July', 'August', 'September', 'October', 'November', 'December',
];
const now = new Date();
const date = new Date(now.getFullYear(), now.getMonth(), now.getDate() - Number(DAYS_AGO));
output.day = MONTHS[date.getMonth()] + ' ' + date.getDate();
output.lastMonth = date.getMonth() !== now.getMonth();
