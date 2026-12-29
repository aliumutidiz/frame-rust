//! The words built-in widgets show, in the app's languages: `{word.memory}`.

/// Key, then English, Turkish, Spanish, Russian, Chinese, Arabic, Persian, French and Vietnamese.
const WORDS: &[(&str, [&str; 9])] = &[
    (
        "processor",
        [
            "Processor",
            "İşlemci",
            "Procesador",
            "Процессор",
            "处理器",
            "المعالج",
            "پردازنده",
            "Processeur", "Bộ xử lý",
        ],
    ),
    (
        "memory",
        [
            "Memory",
            "Bellek",
            "Memoria",
            "Память",
            "内存",
            "الذاكرة",
            "حافظه",
            "Mémoire", "Bộ nhớ",
        ],
    ),
    (
        "graphics",
        [
            "Graphics",
            "Grafik",
            "Gráficos",
            "Графика",
            "显卡",
            "الرسومات",
            "گرافیک",
            "Graphismes", "Đồ hoạ",
        ],
    ),
    (
        "disk",
        [
            "Disk",
            "Disk",
            "Disco",
            "Диск",
            "磁盘",
            "القرص",
            "دیسک",
            "Disque", "Ổ đĩa",
        ],
    ),
    (
        "free",
        [
            "free",
            "boş",
            "libre",
            "свободно",
            "可用",
            "متاح",
            "آزاد",
            "libre", "trống",
        ],
    ),
    (
        "used",
        [
            "used",
            "dolu",
            "usado",
            "занято",
            "已用",
            "مستخدم",
            "پر",
            "utilisé", "đã dùng",
        ],
    ),
    (
        "network",
        [
            "Network",
            "Ağ",
            "Red",
            "Сеть",
            "网络",
            "الشبكة",
            "شبکه",
            "Réseau", "Mạng",
        ],
    ),
    (
        "download",
        [
            "Download",
            "İndirme",
            "Descarga",
            "Загрузка",
            "下载",
            "تنزيل",
            "دانلود",
            "Réception", "Tải xuống",
        ],
    ),
    (
        "upload",
        [
            "Upload",
            "Yükleme",
            "Subida",
            "Отдача",
            "上传",
            "رفع",
            "آپلود",
            "Envoi", "Tải lên",
        ],
    ),
    (
        "battery",
        [
            "Battery",
            "Pil",
            "Batería",
            "Батарея",
            "电池",
            "البطارية",
            "باتری",
            "Batterie", "Pin",
        ],
    ),
    (
        "charging",
        [
            "Charging",
            "Şarjda",
            "Cargando",
            "Заряжается",
            "充电中",
            "قيد الشحن",
            "در حال شارژ",
            "En charge", "Đang sạc",
        ],
    ),
    (
        "noBattery",
        [
            "No battery",
            "Pil yok",
            "Sin batería",
            "Нет батареи",
            "无电池",
            "لا بطارية",
            "بدون باتری",
            "Sans batterie", "Không có pin",
        ],
    ),
    (
        "uptime",
        [
            "Running for",
            "Çalışma süresi",
            "Encendido",
            "Работает",
            "已运行",
            "مدة التشغيل",
            "مدت روشن بودن",
            "Allumé depuis", "Đã chạy",
        ],
    ),
    (
        "nothingPlaying",
        [
            "Nothing playing",
            "Çalan bir şey yok",
            "No suena nada",
            "Ничего не играет",
            "没有播放",
            "لا شيء يعمل",
            "چیزی پخش نمی‌شود",
            "Rien en lecture", "Không phát gì",
        ],
    ),
    (
        "playing",
        [
            "Playing",
            "Çalıyor",
            "Sonando",
            "Играет",
            "播放中",
            "قيد التشغيل",
            "در حال پخش",
            "En lecture", "Đang phát",
        ],
    ),
    (
        "paused",
        [
            "Paused",
            "Duraklatıldı",
            "En pausa",
            "Пауза",
            "已暂停",
            "متوقف",
            "مکث",
            "En pause", "Đã tạm dừng",
        ],
    ),
    (
        "days",
        ["days", "gün", "días", "дней", "天", "يوم", "روز", "jours", "ngày"],
    ),
    (
        "hours",
        [
            "hours",
            "saat",
            "horas",
            "часов",
            "小时",
            "ساعة",
            "ساعت",
            "heures", "giờ",
        ],
    ),
    (
        "minutes",
        [
            "minutes",
            "dakika",
            "minutos",
            "минут",
            "分钟",
            "دقيقة",
            "دقیقه",
            "minutes", "phút",
        ],
    ),
    (
        "today",
        [
            "Today",
            "Bugün",
            "Hoy",
            "Сегодня",
            "今天",
            "اليوم",
            "امروز",
            "Aujourd’hui", "Hôm nay",
        ],
    ),
    (
        "week",
        [
            "Week",
            "Hafta",
            "Semana",
            "Неделя",
            "本周",
            "الأسبوع",
            "هفته",
            "Semaine", "Tuần",
        ],
    ),
    (
        "month",
        [
            "Month",
            "Ay",
            "Mes",
            "Месяц",
            "本月",
            "الشهر",
            "ماه",
            "Mois", "Tháng",
        ],
    ),
    (
        "year",
        ["Year", "Yıl", "Año", "Год", "今年", "السنة", "سال", "Année", "Năm"],
    ),
    (
        "day",
        ["Day", "Gün", "Día", "День", "日", "يوم", "روز", "Jour", "Ngày"],
    ),
    (
        "until",
        ["until", "kaldı", "para", "до", "距离", "حتى", "تا", "avant", "còn"],
    ),
    (
        "newYear",
        [
            "New Year",
            "Yılbaşı",
            "Año Nuevo",
            "Новый год",
            "新年",
            "رأس السنة",
            "سال نو",
            "Nouvel An", "Năm mới",
        ],
    ),
    (
        "feels",
        [
            "Feels like",
            "Hissedilen",
            "Sensación",
            "Ощущается",
            "体感",
            "المحسوسة",
            "احساس",
            "Ressenti", "Cảm giác như",
        ],
    ),
    (
        "humidity",
        [
            "Humidity",
            "Nem",
            "Humedad",
            "Влажность",
            "湿度",
            "الرطوبة",
            "رطوبت",
            "Humidité", "Độ ẩm",
        ],
    ),
    (
        "wind",
        [
            "Wind",
            "Rüzgâr",
            "Viento",
            "Ветер",
            "风速",
            "الرياح",
            "باد",
            "Vent", "Gió",
        ],
    ),
    (
        "sunrise",
        [
            "Sunrise",
            "Gün doğumu",
            "Amanecer",
            "Восход",
            "日出",
            "الشروق",
            "طلوع",
            "Lever du soleil", "Mặt trời mọc",
        ],
    ),
    (
        "sunset",
        [
            "Sunset",
            "Gün batımı",
            "Atardecer",
            "Закат",
            "日落",
            "الغروب",
            "غروب",
            "Coucher du soleil", "Mặt trời lặn",
        ],
    ),
    (
        "moon",
        ["Moon", "Ay", "Luna", "Луна", "月亮", "القمر", "ماه", "Lune", "Mặt trăng"],
    ),
    (
        "total",
        [
            "Total",
            "Toplam",
            "Total",
            "Итого",
            "总计",
            "المجموع",
            "مجموع",
            "Total", "Tổng",
        ],
    ),
    (
        "waiting",
        [
            "Waiting for weather",
            "Hava durumu bekleniyor",
            "Esperando el tiempo",
            "Ждём погоду",
            "正在获取天气",
            "بانتظار الطقس",
            "در انتظار آب‌وهوا",
            "En attente de la météo", "Đang chờ thời tiết",
        ],
    ),
    (
        "clear",
        [
            "Clear",
            "Açık",
            "Despejado",
            "Ясно",
            "晴",
            "صافٍ",
            "صاف",
            "Dégagé", "Trời quang",
        ],
    ),
    (
        "partly",
        [
            "Partly cloudy",
            "Parçalı bulutlu",
            "Intervalos nubosos",
            "Переменная облачность",
            "多云",
            "غائم جزئيًا",
            "نیمه‌ابری",
            "Partiellement nuageux", "Ít mây",
        ],
    ),
    (
        "cloudy",
        [
            "Cloudy",
            "Bulutlu",
            "Nublado",
            "Облачно",
            "阴",
            "غائم",
            "ابری",
            "Nuageux", "Nhiều mây",
        ],
    ),
    (
        "fog",
        [
            "Fog",
            "Sisli",
            "Niebla",
            "Туман",
            "雾",
            "ضباب",
            "مه",
            "Brouillard", "Sương mù",
        ],
    ),
    (
        "drizzle",
        [
            "Drizzle",
            "Çiseleme",
            "Llovizna",
            "Морось",
            "毛毛雨",
            "رذاذ",
            "نم‌نم باران",
            "Bruine", "Mưa phùn",
        ],
    ),
    (
        "rain",
        [
            "Rain",
            "Yağmurlu",
            "Lluvia",
            "Дождь",
            "雨",
            "مطر",
            "باران",
            "Pluie", "Mưa",
        ],
    ),
    (
        "snow",
        [
            "Snow", "Karlı", "Nieve", "Снег", "雪", "ثلج", "برف", "Neige", "Tuyết",
        ],
    ),
    (
        "storm",
        [
            "Thunderstorm",
            "Fırtına",
            "Tormenta",
            "Гроза",
            "雷暴",
            "عاصفة رعدية",
            "رعدوبرق",
            "Orage", "Giông bão",
        ],
    ),
];

/// `key` in `language` (`tr`, `zh-CN`, ...), English when the language is not one of the app's.
#[must_use]
pub fn word(language: &str, key: &str) -> Option<&'static str> {
    let column = match language.split(['-', '_']).next().unwrap_or("") {
        "tr" => 1,
        "es" => 2,
        "ru" => 3,
        "zh" => 4,
        "ar" => 5,
        "fa" => 6,
        "fr" => 7,
        "vi" => 8,
        _ => 0,
    };
    WORDS
        .iter()
        .find(|(known, _)| *known == key)
        .map(|(_, words)| words[column])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_come_in_the_apps_languages() {
        assert_eq!(word("tr", "memory"), Some("Bellek"));
        assert_eq!(word("zh-CN", "rain"), Some("雨"));
        assert_eq!(word("fr", "memory"), Some("Mémoire"));
        assert_eq!(word("fr-CH", "rain"), Some("Pluie"));
        assert_eq!(word("vi", "memory"), Some("Bộ nhớ"));
        assert_eq!(word("vi-VN", "rain"), Some("Mưa"));
        assert_eq!(word("de-DE", "rain"), Some("Rain"));
        assert_eq!(word("tr", "nonsense"), None);
    }
}
