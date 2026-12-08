import Foundation

/// Times the way the design writes them: "1:04 am", "Yesterday", "Sunday", "2 Dec".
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

    /// "Yesterday, 6:40 pm", "today 9:14".
    static func long(_ raw: String, now: Date = Date()) -> String {
        guard let date = Format.date(raw) else { return raw }
        let cal = Calendar.current
        let time = clock.string(from: date)
        if cal.isDateInToday(date) { return "Today, \(time)" }
        return "\(short(date, now: now)), \(time)"
    }

    static func clockTime(_ raw: String) -> String {
        guard let date = Format.date(raw) else { return "" }
        return clock.string(from: date)
    }
}
