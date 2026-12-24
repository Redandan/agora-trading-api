import java.nio.file.*;

/**
 * Checks this machine's {@code Math.exp} against a recorded file, in the interpreter and
 * after JIT compilation. Reads one file and prints; changes nothing.
 * Usage: {@code java ExpProbe.java exp-aarch64.txt}
 */
public class ExpProbe {
    public static void main(String[] args) throws Exception {
        var lines = Files.readAllLines(Path.of(args[0]));
        double[] inputs = new double[lines.size()];
        long[] expected = new long[lines.size()];
        for (int i = 0; i < inputs.length; i++) {
            String[] parts = lines.get(i).split(" ");
            inputs[i] = Double.longBitsToDouble(Long.parseUnsignedLong(parts[0], 16));
            expected[i] = Long.parseUnsignedLong(parts[1], 16);
        }
        long first = 0, hot = 0;
        for (int pass = 0; pass < 500; pass++) {
            for (int i = 0; i < inputs.length; i++) {
                if (Double.doubleToLongBits(Math.exp(inputs[i])) != expected[i]) {
                    if (pass == 0) first++; else hot++;
                }
            }
        }
        System.out.println(System.getProperty("os.arch") + " " + System.getProperty("java.runtime.version")
                + " samples=" + inputs.length + " mismatches first pass=" + first + " later passes=" + hot);
    }
}
