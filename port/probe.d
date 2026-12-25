/// Prints what the D code of btdu makes of inputs; see probe.py.
/// Reads lines with a kind and arguments, all separated by tabs. Strings are in hexadecimal.
/// Prints one line with the result for each.
module probe;

import std.algorithm;
import std.array;
import std.conv;
import std.format;
import std.random;
import std.range : iota;
import std.stdio;
import std.string;

import ae.utils.time.parsedur : parseDuration;

import btdu.common;
import btdu.paths;
import btdu.state;
static import btdu.ui.browser;
import btdu.ui.pathabbrev;

string unhex(const(char)[] s)
{
	string result;
	foreach (i; 0 .. s.length / 2)
		result ~= cast(char) s[i * 2 .. i * 2 + 2].to!ubyte(16);
	return result;
}

string hex(const(char)[] s)
{
	return s.representation.map!(c => format!"%02x"(c)).join;
}

/// Subvolumes are separated by ':', names by '/'.
GlobalPath parsePath(string text)
{
	auto path = GlobalPath(null, &subPathRoot);
	bool first = true;
	foreach (part; text.split(":"))
	{
		if (!first)
			path.parent = new GlobalPath(path.parent, path.subPath);
		first = false;
		path.subPath = &subPathRoot;
		foreach (name; part.split("/"))
			if (name.length)
				path.subPath = path.subPath.appendName(name);
	}
	return path;
}

string run(string[] a)
{
	switch (a[0])
	{
		case "size":
			auto size = a[1].to!ulong * real(a[2].to!ulong) / a[3].to!ulong;
			return [
				humanSize(size, false).to!string, humanSize(size, true).to!string,
				humanRelSize(size, false).to!string, humanRelSize(0 - size, true).to!string,
			].join("|");
		case "duration":
			return humanDuration(a[1].to!ulong / real(a[2].to!ulong)).to!string;
		case "parse_size":
			import std.math : round;
			return format!"%.0f"(round(parseSize(a[1].unhex)));
		case "parse_duration":
			return parseDuration(a[1].unhex).total!"hnsecs".to!string;
		case "normalize":
			import std.path : buildNormalizedPath;
			return a[1].unhex.buildNormalizedPath.hex;
		case "rule":
			auto path = SamplePath(browserRootPtr, parsePath(a[2].unhex));
			return path.matches(parsePathPattern("/fs/" ~ a[1].unhex, "/fs")).to!string;
		case "choose":
			pathRules = null;
			foreach (rule; a[1].splitter(",").filter!(r => r.length))
				pathRules ~= PathRule(rule[0] == 'p' ? PathRule.Type.prefer : PathRule.Type.ignore,
					parsePathPattern("/fs/" ~ rule[1 .. $].unhex, "/fs"));
			auto paths = a[2].splitter(",").map!(p => parsePath(p.unhex)).array;
			return selectRepresentativeIndex(paths).to!string;
		case "compare":
			auto b = parsePath(a[2].unhex);
			auto c = parsePath(a[1].unhex).opCmp(b);
			return (c < 0 ? -1 : c > 0 ? 1 : 0).to!string;
		case "print":
			return parsePath(a[1].unhex).to!string.hex;
		case "abbreviate":
			string neighbor(const(char)[] s) { return s == "-" ? null : s.unhex; }
			return abbreviatePath(a[1].unhex, neighbor(a[2]), neighbor(a[3]), a[4].to!size_t)
				.segments.map!(s => (s.isUnique ? "u" : "c") ~ s.text.to!string.hex).join(",");
		case "sector":
			totalSize = a[1].to!ulong;
			return diskMap.sampleIndexToSector(a[2].to!ulong).to!string;
		case "positions":
			auto random = Random(a[1].to!uint);
			auto seed = random.uniform!uint;
			rndGen = Random(seed);
			return seed.to!string ~ "," ~ iota(5).map!(_ => uniform(0, a[2].to!ulong).to!string).join(",");
		case "undiscovered":
			auto directory = new BrowserPath;
			directory.forceAggregateData();
			int items;
			foreach (samples, count; a[1].splitter(",").map!(to!size_t).array)
				foreach (_; 0 .. count)
				{
					auto item = directory.appendName(format!"%d"(items++));
					item.forceAggregateData();
					item.addSamples(SampleType.represented, samples, null, 0);
				}
			browserRoot.forceAggregateData();
			browserRoot.resetNodeSamples(SampleType.represented);
			browserRoot.addSamples(SampleType.represented, a[3].to!ulong, null, 0);
			numSingleSampleGroups = a[2].to!size_t;
			return __traits(getMember, btdu.ui.browser, "estimateUndiscoveredStr")(directory); // it is private
		default:
			throw new Exception("Unknown kind");
	}
}

void main()
{
	foreach (line; stdin.byLine)
	{
		auto fields = line.idup.split("\t");
		try
			writeln(run(fields));
		catch (Exception e)
			writeln("error");
	}
}
