package dev.felle.crashdoctor;

import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import java.util.stream.Collectors;

/** Removes private details. The rules are in redaction.json, which the Python version reads too. */
final class Redactor {
    static final int FLAGS = Pattern.CASE_INSENSITIVE | Pattern.UNICODE_CASE | Pattern.UNICODE_CHARACTER_CLASS
        | Pattern.MULTILINE | Pattern.UNIX_LINES;
    private static final Pattern ANSI = Pattern.compile("\\x1b\\[[0-9;?]*[ -/]*[@-~]");
    private static final Pattern INVISIBLE = Pattern.compile(
        "[\\x00-\\x08\\x0b-\\x1f\\x7f-\\x9f\\u00ad\\u061c\\u200b-\\u200f\\u2028-\\u202e\\u2060-\\u206f\\ufeff]");
    private static final Pattern MACRO = Pattern.compile("\\{\\{(\\w+)}}");
    private static final Pattern EDGES = Pattern.compile("\\A\\s+|\\s+\\z", Pattern.UNICODE_CHARACTER_CLASS);
    private static final Pattern SPACE = Pattern.compile("\\s+", Pattern.UNICODE_CHARACTER_CLASS);
    private static final Pattern DIGITS = Pattern.compile("\\p{Nd}+");

    private record Rule(Pattern pattern, String replacement) {}

    private final List<Pattern> harvest = new ArrayList<>();
    private final List<Rule> rules = new ArrayList<>(), messages = new ArrayList<>();
    private final Set<String> stop = new HashSet<>();

    @SuppressWarnings("unchecked")
    Redactor(Map<String, Object> data) {
        Map<String, String> defs = new HashMap<>();
        ((Map<String, Object>) data.get("defs")).forEach((name, p) -> defs.put(name, expand((String) p, defs)));
        for (Object p : (List<Object>) data.get("harvest")) harvest.add(Pattern.compile(expand((String) p, defs), FLAGS));
        for (Object r : (List<Object>) data.get("rules")) {
            List<String> rule = (List<String>) r;
            Rule compiled = new Rule(Pattern.compile(expand(rule.get(1), defs), FLAGS), rule.get(2));
            rules.add(compiled);
            if (Set.of("chat", "server chat", "server command", "private command").contains(rule.get(0))) messages.add(compiled);
        }
        stop.addAll((List<String>) data.get("stop_names"));
    }

    private static String expand(String pattern, Map<String, String> defs) {
        return MACRO.matcher(pattern).replaceAll(m -> Matcher.quoteReplacement(defs.get(m.group(1))));
    }

    /** One kind of line end, no colour codes and no invisible characters that could hide a name. */
    static String normalize(String text) {
        return INVISIBLE.matcher(ANSI.matcher(text).replaceAll("").replace("\r\n", "\n").replace('\r', '\n')).replaceAll("");
    }

    static String strip(String text) { return EDGES.matcher(text).replaceAll(""); }

    /** Account, computer and server names the log gives away, so they can be removed everywhere else too. */
    List<String> names(String text) {
        Set<String> found = new HashSet<>();
        for (Pattern pattern : harvest) {
            Matcher m = pattern.matcher(text);
            while (m.find()) {
                String raw = strip(m.group(1)), plain = strip(unquote(raw));
                List<String> forms = new ArrayList<>(List.of(raw, plain, plain.replace(" ", "%20"), plain.replace(" ", "+")));
                forms.addAll(List.of(SPACE.split(plain)));
                for (String name : forms) {
                    int length = name.codePointCount(0, name.length());
                    if (length >= 3 && !stop.contains(name.toLowerCase(Locale.ROOT)) && !name.contains("<")
                        && !(length < 12 && DIGITS.matcher(name).matches())) found.add(name);
                }
            }
        }
        return found.stream().sorted(Comparator.comparingInt((String n) -> -n.codePointCount(0, n.length()))
            .thenComparing(Comparator.naturalOrder())).toList();
    }

    /** Ignore crash signatures typed by players while preserving the original line breaks. */
    String withoutMessages(String text) {
        for (Rule rule : messages) text = rule.pattern.matcher(text).replaceAll(rule.replacement);
        return text;
    }

    /** Text must be normalized. The number of lines stays the same. */
    String clean(String text, List<String> names) {
        for (Rule rule : rules) text = rule.pattern.matcher(text).replaceAll(rule.replacement);
        for (int start = 0; start < names.size(); start += 200) {
            String group = names.subList(start, Math.min(start + 200, names.size())).stream().map(Pattern::quote).collect(Collectors.joining("|"));
            text = Pattern.compile("(?<![^\\W_])(?:" + group + ")(?![^\\W_])", FLAGS).matcher(text).replaceAll("<USER>");
        }
        return text;
    }

    /** Percent decoding that leaves anything malformed, and plus signs, alone. */
    private static String unquote(String text) {
        if (text.indexOf('%') < 0) return text;
        StringBuilder out = new StringBuilder();
        for (int i = 0; i < text.length();) {
            ByteArrayOutputStream bytes = new ByteArrayOutputStream();
            while (i + 2 < text.length() && text.charAt(i) == '%' && hex(text.charAt(i + 1)) >= 0 && hex(text.charAt(i + 2)) >= 0) {
                bytes.write(hex(text.charAt(i + 1)) << 4 | hex(text.charAt(i + 2)));
                i += 3;
            }
            if (bytes.size() > 0) out.append(bytes.toString(StandardCharsets.UTF_8));
            else out.append(text.charAt(i++));
        }
        return out.toString();
    }

    private static int hex(char c) { return c < 128 ? Character.digit(c, 16) : -1; }
}
