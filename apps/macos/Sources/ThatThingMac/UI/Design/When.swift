import Foundation

enum When {
    private static let clock: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "h:mm a"
        f.amSymbol = "am"
        f.pmSymbol = "pm"
        return f
    }()

    private static let weekday: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "EEEE"
        return f
    }()

    private static let dayMonth: DateFormatter = {
        let f = DateFormatter()
        f.setLocalizedDateFormatFromTemplate("d MMM")
        return f
    }()

    private static let dayMonthYear: DateFormatter = {
        let f = DateFormatter()
        f.setLocalizedDateFormatFromTemplate("d MMM yyyy")
        return f
    }()

    static func short(_ raw: String, now: Date = Date()) -> String {
        guard let date = Format.date(raw) else { return "" }
        return short(date, now: now)
    }

    static func short(_ date: Date, now: Date = Date()) -> String {
        let cal = Calendar.current
        if cal.isDateInToday(date) { return clock.string(from: date) }
        if cal.isDateInYesterday(date) { return "Yesterday" }
        if let days = cal.dateComponents([.day], from: cal.startOfDay(for: date), to: cal.startOfDay(for: now)).day, days < 7, days > 0 {
            return weekday.string(from: date)
        }
        return cal.isDate(date, equalTo: now, toGranularity: .year) ? dayMonth.string(from: date) : dayMonthYear.string(from: date)
    }

    /// A calendar day such as `2026-11-30`, which has no time or time zone.
    static func day(_ raw: String) -> String {
        let parts = raw.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3,
            let date = Calendar.current.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2]))
        else { return raw }
        return dayMonthYear.string(from: date)
    }

    static func long(_ raw: String, now: Date = Date()) -> String {
        guard let date = Format.date(raw) else { return raw }
        let cal = Calendar.current
        let time = clock.string(from: date)
        if cal.isDateInToday(date) { return "Today, \(time)" }
        return "\(short(date, now: now)), \(time)"
    }
}
