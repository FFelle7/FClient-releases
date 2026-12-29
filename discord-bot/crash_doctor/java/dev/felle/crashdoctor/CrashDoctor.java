package dev.felle.crashdoctor;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.PrintStream;
import java.io.UncheckedIOException;
import java.nio.charset.Charset;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import java.util.zip.GZIPInputStream;

/**
 * Reads a Minecraft log, strips private details and explains how to fix the problem.
 * No dependencies. Gives the same answers as crash_doctor.py, from the same rule files.
 */
public final class CrashDoctor {
    public static final int MAX_BYTES = 8 * 1024 * 1024;
    private static final int HEAD = 500_000, TAIL = 1_500_000;
    private static final Map<String, Object> CATALOG = load("signatures.json");
    private static final Redactor REDACTOR = new Redactor(load("redaction.json"));
    private static final Pattern STARTED = compile((String) CATALOG.get("started"));
    private static final Pattern UNSAFE = compile("[^\\w .,:+()/$-]");
    private static final Map<String, Pattern> ENVIRONMENT = new LinkedHashMap<>();
    private static final List<Signature> SIGNATURES = new ArrayList<>();

    static {
        for (Object e : list(CATALOG, "environment")) ENVIRONMENT.put((String) ((List<?>) e).get(0), compile((String) ((List<?>) e).get(1)));
        for (Object s : list(CATALOG, "signatures")) SIGNATURES.add(new Signature(map(s)));
    }

    /** Another problem seen in the same log. */
    public record Finding(String signatureId, String issue, String severity) {}

    /** The most likely problem and how to fix it. Every value is already redacted. */
    public record Report(String status, String signatureId, String issue, String severity, String likelyCause,
                         List<String> exactPlayerFixSteps, String safeModeFlag, String snippet, Map<String, String> details,
                         Map<String, String> environment, List<Finding> otherFindings) {
        /** A message ready to paste in Discord, always under the 2000 character limit. */
        public String discord() { return CrashDoctor.discord(this); }

        public String text() { return CrashDoctor.text(this); }

        public String json() { return Json.write(map()); }

        Map<String, Object> map() {
            Map<String, Object> out = new LinkedHashMap<>();
            out.put("status", status);
            out.put("signature_id", signatureId);
            out.put("issue", issue);
            out.put("severity", severity);
            out.put("likely_cause", likelyCause);
            out.put("exact_player_fix_steps", exactPlayerFixSteps);
            out.put("safe_mode_flag", safeModeFlag);
            out.put("snippet", snippet);
            out.put("details", details);
            out.put("environment", environment);
            List<Object> others = new ArrayList<>();
            for (Finding f : otherFindings) {
                Map<String, Object> other = new LinkedHashMap<>();
                other.put("signature_id", f.signatureId);
                other.put("issue", f.issue);
                other.put("severity", f.severity);
                others.add(other);
            }
            out.put("other_findings", others);
            out.put("discord", discord());
            return out;
        }
    }

    private static final class Signature {
        final Map<String, Object> data;
        final List<Pattern> any = new ArrayList<>(), all = new ArrayList<>();
        final Map<String, Pattern> details = new LinkedHashMap<>();

        Signature(Map<String, Object> data) {
            this.data = data;
            for (Object p : list(data, "any")) any.add(compile((String) p));
            for (Object p : list(data, "all")) all.add(compile((String) p));
            if (data.containsKey("details")) map(data.get("details")).forEach((k, p) -> details.put(k, compile((String) p)));
        }

        /** Where the log shows this problem, or -1. */
        int find(String text) {
            int first = -1;
            for (Pattern p : all) {
                Matcher m = p.matcher(text);
                if (!m.find()) return -1;
                if (first < 0) first = m.start();
            }
            if (any.isEmpty()) return first;
            for (Pattern p : any) {
                Matcher m = p.matcher(text);
                if (m.find()) return m.start();
            }
            return -1;
        }

        boolean is(String flag) { return Boolean.TRUE.equals(data.get(flag)); }
    }

    private record Hit(Signature signature, int at) {}

    private CrashDoctor() {}

    /** The text with private details replaced. Line numbers stay the same. */
    public static String redact(String text) {
        text = Redactor.normalize(text);
        return REDACTOR.clean(text, REDACTOR.names(text));
    }

    public static Report diagnose(Path log) throws IOException {
        try (InputStream in = Files.newInputStream(log)) {
            return diagnose(decode(in.readNBytes(256 * 1024 * 1024)));
        }
    }

    public static Report diagnose(String log) {
        String whole = clip(Redactor.normalize(log));
        List<String> names = REDACTOR.names(whole);
        String text = REDACTOR.withoutMessages(whole);
        List<Hit> found = new ArrayList<>();
        for (Signature s : SIGNATURES) {
            int at = s.find(text);
            if (at >= 0) found.add(new Hit(s, at));
        }
        Map<String, String> environment = values(ENVIRONMENT, text, names, 0);
        if (found.isEmpty()) {
            boolean started = STARTED.matcher(text).find();
            Map<String, Object> d = map(CATALOG.get(started ? "no_crash" : "unknown"));
            return new Report(started ? "healthy" : "unknown", null, (String) d.get("issue"), "none", (String) d.get("cause"),
                strings(d, "steps"), null, "", Map.of(), environment, List.of());
        }
        Signature main = found.get(0).signature;
        int at = found.get(0).at;
        List<Finding> others = new ArrayList<>();
        for (Hit h : found.subList(1, found.size())) {
            if (others.size() < 3 && !h.signature.is("generic") && !h.signature.is("healthy")) {
                Map<String, Object> d = h.signature.data;
                others.add(new Finding((String) d.get("id"), (String) d.get("issue"), (String) d.get("severity")));
            }
        }
        Map<String, Object> d = main.data;
        return new Report(main.is("healthy") ? "healthy" : "diagnosed", (String) d.get("id"), (String) d.get("issue"), (String) d.get("severity"),
            (String) d.get("cause"), strings(d, "steps"), (String) d.get("safe_mode_flag"), snippet(text, at, names),
            values(main.details, text, names, lineStart(text, at)), environment, List.copyOf(others));
    }

    /** Text from a .log, .txt or .log.gz file, whatever encoding the launcher or shell saved it in. */
    public static String decode(byte[] data) throws IOException {
        boolean compressed = data.length > 1 && data[0] == 0x1f && data[1] == (byte) 0x8b;
        if (compressed) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            try (InputStream in = new GZIPInputStream(new ByteArrayInputStream(data))) {
                byte[] buffer = new byte[65536];
                for (int n; out.size() <= MAX_BYTES && (n = in.read(buffer, 0, Math.min(buffer.length, MAX_BYTES + 1 - out.size()))) > 0;) out.write(buffer, 0, n);
            } catch (EOFException cutOff) {
                // The game was still writing it, or the upload stopped. What is there can still help.
            } catch (IOException damaged) {
                throw new IOException("That compressed log is damaged.");
            }
            data = out.toByteArray();
        }
        int zeros = 0, odd = 0;
        for (int i = 1; i < Math.min(200, data.length); i += 2, odd++) if (data[i] == 0) zeros++;
        Charset charset = StandardCharsets.UTF_8;
        if (data.length > 1 && data[0] == (byte) 0xfe && data[1] == (byte) 0xff) charset = StandardCharsets.UTF_16BE;
        else if (zeros > odd / 2 || data.length > 1 && data[0] == (byte) 0xff && data[1] == (byte) 0xfe) charset = StandardCharsets.UTF_16LE;
        String text;
        if (data.length > MAX_BYTES) {
            // Gzip is inflated only to the limit. Raw files can also keep their end.
            int cut = compressed ? MAX_BYTES : MAX_BYTES / 4;
            int start = data.length - (MAX_BYTES - cut);
            if (charset != StandardCharsets.UTF_8) start += start % 2;
            if (start > data.length) start = data.length;
            text = completeLines(new String(data, 0, cut, charset), new String(data, start, data.length - start, charset));
        } else text = new String(data, charset);
        return text.startsWith("\ufeff") ? text.substring(1) : text;
    }

    /** Drops the middle of a huge log, on line ends so no half of a private value is left. */
    private static String clip(String text) {
        if (text.codePointCount(0, text.length()) <= HEAD + TAIL) return text;
        return completeLines(text.substring(0, text.offsetByCodePoints(0, HEAD)),
                text.substring(text.offsetByCodePoints(text.length(), -TAIL - 1)));
    }

    /** Never expose part of a line whose privacy marker was cut away. */
    private static String completeLines(String head, String tail) {
        int end = Math.max(head.lastIndexOf('\n'), head.lastIndexOf('\r')) + 1;
        Matcher boundary = Pattern.compile("\\r\\n?|\\n").matcher(tail);
        return head.substring(0, end) + (boundary.find() ? tail.substring(boundary.end()) : "");
    }

    private static int lineStart(String text, int at) { return text.lastIndexOf('\n', at - 1) + 1; }

    private static Map<String, String> values(Map<String, Pattern> patterns, String text, List<String> names, int start) {
        Map<String, String> out = new LinkedHashMap<>();
        patterns.forEach((key, pattern) -> {
            String value = value(pattern, text, names, start);
            if (!value.isEmpty()) out.put(key, value);
        });
        return out;
    }

    /** What the pattern captures, read again from the redacted line so nothing private comes along. */
    private static String value(Pattern pattern, String text, List<String> names, int start) {
        Matcher m = pattern.matcher(text);
        if (!m.find(start) && (start == 0 || !m.find(0))) return "";
        int group = m.groupCount();
        while (m.group(group) == null) group--;
        int from = lineStart(text, m.start(group)), to = text.indexOf('\n', m.start(group));
        m = pattern.matcher(REDACTOR.clean(text.substring(from, to < 0 ? text.length() : to), names));
        if (!m.find()) return "";
        List<String> parts = new ArrayList<>();
        for (int g = 1; g <= m.groupCount(); g++) if (m.group(g) != null && !m.group(g).isEmpty()) parts.add(m.group(g));
        return Redactor.strip(cut(UNSAFE.matcher(String.join(", ", parts)).replaceAll(""), 80));
    }

    private static String cut(String text, int points) {
        return text.codePointCount(0, text.length()) <= points ? text : text.substring(0, text.offsetByCodePoints(0, points));
    }

    /** The matching line and the few after it. */
    private static String snippet(String text, int at, List<String> names) {
        int start = lineStart(text, at), end = start - 1;
        for (int i = 0; i < 12; i++) {
            end = text.indexOf('\n', end + 1);
            if (end < 0) { end = text.length(); break; }
        }
        StringBuilder out = new StringBuilder();
        int lines = 0, points = 0;
        for (String line : REDACTOR.clean(text.substring(start, end), names).split("\n", -1)) {
            line = END.matcher(line).replaceAll("").replace('`', '\'').replace("@", "@\u200b");
            int length = line.codePointCount(0, line.length());
            if (length > 240) { line = cut(line, 237) + "..."; length = 240; }
            if (length > 0 && lines < 6 && points + length < 700) {
                out.append(line).append('\n');
                lines++;
                points += length + 1;
            }
        }
        return out.isEmpty() ? "" : out.substring(0, out.length() - 1);
    }

    private static final Pattern END = Pattern.compile("\\s+\\z", Pattern.UNICODE_CHARACTER_CLASS);

    private static List<String> facts(Report r) {
        List<String> out = new ArrayList<>();
        if (!r.details.isEmpty()) out.add("Details: " + joined(r.details));
        if (!r.environment.isEmpty()) out.add("Setup: " + joined(r.environment));
        return out;
    }

    private static String joined(Map<String, String> values) {
        return String.join(", ", values.entrySet().stream().map(e -> e.getKey() + " " + e.getValue()).toList());
    }

    private static void steps(List<String> lines, String indent, Report r) {
        for (int i = 0; i < r.exactPlayerFixSteps.size(); i++) lines.add(indent + (i + 1) + ". " + r.exactPlayerFixSteps.get(i));
    }

    private static String discord(Report r) {
        List<String> lines = new ArrayList<>(List.of(map(CATALOG.get("icons")).get(r.severity) + " **" + r.issue + "**", r.likelyCause, "", "**What to do**"));
        steps(lines, "", r);
        if (r.safeModeFlag != null) lines.addAll(List.of("", "**Safe mode:** `" + r.safeModeFlag + "`", (String) CATALOG.get("safe_mode_help")));
        if (!r.otherFindings.isEmpty()) lines.addAll(List.of("", "Also in this log: " + String.join("; ", r.otherFindings.stream().map(Finding::issue).toList())));
        if (!facts(r).isEmpty()) lines.add("");
        for (String fact : facts(r)) lines.add("`" + cut(fact, 240) + "`");
        String text = String.join("\n", lines), snippet = r.snippet;
        while (!snippet.isEmpty() && snippet.length() > 1900 - text.length() - 10) snippet = snippet.substring(0, Math.max(0, snippet.lastIndexOf('\n')));
        return snippet.isEmpty() ? text : text + "\n```\n" + snippet + "\n```";
    }

    private static String text(Report r) {
        List<String> lines = new ArrayList<>(List.of(r.issue, "Severity: " + r.severity, "", r.likelyCause, "", "What to do"));
        steps(lines, "  ", r);
        if (r.safeModeFlag != null) lines.addAll(List.of("", "Safe mode: " + r.safeModeFlag, (String) CATALOG.get("safe_mode_help")));
        if (!r.otherFindings.isEmpty()) {
            lines.addAll(List.of("", "Also in this log:"));
            for (Finding f : r.otherFindings) lines.add("  " + f.issue);
        }
        if (!facts(r).isEmpty()) lines.add("");
        lines.addAll(facts(r));
        if (!r.snippet.isEmpty()) lines.addAll(List.of("", "From the log, with private details removed:", r.snippet));
        return String.join("\n", lines);
    }

    private static Pattern compile(String pattern) { return Pattern.compile(pattern, Redactor.FLAGS); }

    @SuppressWarnings("unchecked")
    private static Map<String, Object> map(Object value) { return (Map<String, Object>) value; }

    @SuppressWarnings("unchecked")
    private static List<Object> list(Map<String, Object> data, String key) { return (List<Object>) data.getOrDefault(key, List.of()); }

    private static List<String> strings(Map<String, Object> data, String key) { return list(data, key).stream().map(String.class::cast).toList(); }

    private static Map<String, Object> load(String name) {
        try (InputStream in = CrashDoctor.class.getResourceAsStream(name)) {
            if (in == null) throw new IllegalStateException("Missing " + name);
            return map(Json.parse(new String(in.readAllBytes(), StandardCharsets.UTF_8)));
        } catch (IOException error) {
            throw new UncheckedIOException(error);
        }
    }

    public static void main(String[] args) {
        PrintStream out = new PrintStream(System.out, false, StandardCharsets.UTF_8);
        String mode = args.length == 2 ? args[0] : args.length == 1 && args[0].equals("--batch") ? "--batch" : "--text";
        if (args.length < 1 || args.length > 2 || !List.of("--text", "--json", "--discord", "--redact", "--batch").contains(mode)) {
            System.err.println("Usage: java -jar crash-doctor.jar [--json | --discord | --redact] <log file, or - for standard input>");
            System.exit(2);
        }
        try {
            String source = args[args.length - 1];
            byte[] data;
            try (InputStream in = source.equals("-") || mode.equals("--batch") ? System.in : Files.newInputStream(Path.of(source))) {
                data = in.readNBytes(256 * 1024 * 1024);
            }
            if (mode.equals("--batch")) {
                // For tests: a JSON list of logs in, a list of [redacted, report] out.
                List<Object> results = new ArrayList<>();
                for (Object log : (List<?>) Json.parse(new String(data, StandardCharsets.UTF_8))) results.add(List.of(redact((String) log), diagnose((String) log).map()));
                out.println(Json.write(results));
            } else {
                String log = decode(data);
                out.print((mode.equals("--redact") ? redact(log) : switch (mode) {
                    case "--json" -> diagnose(log).json();
                    case "--discord" -> diagnose(log).discord();
                    default -> diagnose(log).text();
                }) + "\n");
            }
            out.flush();
        } catch (IOException | RuntimeException error) {
            // Never print the path. It usually contains the player's name.
            System.err.println("That compressed log is damaged.".equals(error.getMessage()) ? error.getMessage()
                : "Could not read that file (" + error.getClass().getSimpleName() + ").");
            System.exit(2);
        }
    }
}
