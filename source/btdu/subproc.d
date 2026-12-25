/*
 * Copyright (C) 2020, 2021, 2022, 2023, 2025  Vladimir Panteleev <btdu@cy.md>
 *
 * This program is free software; you can redistribute it and/or
 * modify it under the terms of the GNU General Public
 * License v2 as published by the Free Software Foundation.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU
 * General Public License for more details.
 *
 * You should have received a copy of the GNU General Public
 * License along with this program; if not, write to the
 * Free Software Foundation, Inc., 59 Temple Place - Suite 330,
 * Boston, MA 021110-1307, USA.
 */

/// Subprocess management
module btdu.subproc;

import core.sys.posix.signal;
import core.sys.posix.unistd;

import std.algorithm.iteration;
import std.algorithm.mutation;
import std.algorithm.searching;
import std.conv;
import std.exception;
import std.file;
import std.process;
import std.socket;
import std.stdio : stdin;
import std.string;

import ae.utils.array;

import btrfs.c.kernel_shared.ctree;

import btdu.alloc;
import btdu.common;
import btdu.paths;
import btdu.proto;
import btdu.state;

/// Represents one managed subprocess
struct Subprocess
{
	Pipe pipe;
	Socket socket;
	Pid pid;
	Seed seed;
	ulong* sampleLimit;  /// Points to limit value; ulong.max means no limit

	void start()
	{
		assert(pid is Pid.init && socket is null, "Subprocess already started");
		assert(sampleLimit, "sampleLimit not configured");

		pipe = .pipe();
		socket = new Socket(cast(socket_t)pipe.readEnd.fileno.dup, AddressFamily.UNSPEC);
		socket.blocking = false;

		pid = spawnProcess(
			[
				thisExePath,
				"--subprocess",
				"--seed", seed.text,
				"--physical=" ~ physical.text,
				"--",
				fsPath,
			],
			stdin,
			pipe.writeEnd,
		);
	}

	void pause(bool doPause)
	{
		pid.kill(doPause ? SIGSTOP : SIGCONT);
	}

	private void closeDescriptors()
	{
		if (socket)
		{
			socket.close();
			socket = null;
		}
		pipe.readEnd.close();
		pipe.writeEnd.close();
		pipe = Pipe.init;
	}

	void terminate()
	{
		// Close pipe first to avoid subprocess getting SIGPIPE while trying to write
		closeDescriptors();
		// Kill and wait for subprocess
		if (pid !is Pid.init)
		{
			pid.kill(SIGTERM);
			pid.wait();
			pid = Pid.init;
		}
	}

	/// Receive buffer
	private ubyte[] buf;
	/// Section of buffer containing received and unparsed data
	private size_t bufStart, bufEnd;

	/// Check if more data is wanted (called by proto.parse before each message)
	bool wantData()
	{
		return browserRoot.getSamples(SampleType.represented) < *sampleLimit;
	}

	/// Called when select() identifies that the process wrote something.
	/// Reads one datum; returns `true` if there is more to read.
	bool handleInput()
	{
		assert(!rebuildInProgress(), "handleInput() called during rebuild");

		auto data = buf[bufStart .. bufEnd];
		auto bytesNeeded = parse(data, this);
		bufStart = bufEnd - data.length;
		if (bufStart == bufEnd)
			bufStart = bufEnd = 0;

		if (bytesNeeded == 0)
			return false;

		if (buf.length < bufEnd + bytesNeeded)
		{
			// Moving remaining data to the start of the buffer
			// may allow us to avoid an allocation.
			if (bufStart > 0)
			{
				copy(buf[bufStart .. bufEnd], buf[0 .. bufEnd - bufStart]);
				bufEnd -= bufStart;
				bufStart -= bufStart;
			}
			if (buf.length < bufEnd + bytesNeeded)
			{
				buf.length = bufEnd + bytesNeeded;
				buf.length = buf.capacity;
			}
		}
		auto received = read(pipe.readEnd.fileno, buf.ptr + bufEnd, buf.length - bufEnd);
		enforce(received != 0, "Unexpected subprocess termination");
		if (received == Socket.ERROR)
		{
			errnoEnforce(wouldHaveBlocked, "Subprocess read error");
			return false; // Done
		}
		bufEnd += received;
		return true; // Not done
	}

	void handleMessage(StartMessage m)
	{
		if (!totalSize)
		{
			totalSize = m.totalSize;
			fsid = m.fsid;
			devices = m.devices;
		}
	}

	void handleMessage(NewRootMessage m)
	{
		// Discard root info from before the last deletion
		if (m.generation < currentGeneration)
			return;

		if (m.rootID in globalRoots)
			return;

		RootInfo info;
		if (m.parentRootID || m.name.length)
			info.path = new GlobalPath(
				(m.parentRootID in globalRoots).enforce("Unknown parent root").path,
				subPathRoot.appendPath(m.name),
			);
		else
		if (m.rootID == BTRFS_FS_TREE_OBJECTID)
			info.path = new GlobalPath(null, &subPathRoot);
		else
		if (m.rootID == BTRFS_ROOT_TREE_OBJECTID)
			info.path = new GlobalPath(null, subPathRoot.appendName("\0ROOT_TREE"));
		else
		{
			info.path = new GlobalPath(null, subPathRoot.appendName(format!"\0TREE_%d"(m.rootID)));
			info.isOrphan = true;
		}

		globalRoots[m.rootID] = info;
	}

	private struct Result
	{
		Offset offset;
		ulong sampleIndex;  /// 0-based index in [0, totalSize)
		uint generation;    /// Generation counter for cache invalidation
		BrowserPath* browserPath;
		RootInfo* inodeRoot;
		bool haveInode, havePath;
		bool ignoringOffset;
		DiskMap.SectorCategory category;
		bool hasNonOrphanInode;  /// Track if any inode is from a live (non-orphaned) tree
	}
	private Result result;
	private FastAppender!GlobalPath allPaths;

	void handleMessage(ResultStartMessage m)
	{
		result.offset = m.offset;
		result.sampleIndex = m.sampleIndex;
		result.generation = m.generation;
		result.browserPath = browserRootPtr;
		static immutable flagNames = [
			"DATA",
			"SYSTEM",
			"METADATA",
			"RAID0",
			"RAID1",
			"DUP",
			"RAID10",
			"RAID5",
			"RAID6",
			"RAID1C3",
			"RAID1C4",
		].amap!(s => "\0" ~ s);
		if (result.offset.logical == logicalOffsetHole)
		{
			result.browserPath = result.browserPath.appendName("\0UNALLOCATED");
			result.category = DiskMap.SectorCategory.unallocated;
		}
		else if (result.offset.logical == logicalOffsetSlack)
		{
			result.browserPath = result.browserPath.appendName("\0SLACK");
			result.category = DiskMap.SectorCategory.slack;
		}
		else
		{
			if ((m.chunkFlags & BTRFS_BLOCK_GROUP_PROFILE_MASK) == 0)
				result.browserPath = result.browserPath.appendName("\0SINGLE");
			// Determine category from chunk type flags
			if (m.chunkFlags & BTRFS_BLOCK_GROUP_SYSTEM)
				result.category = DiskMap.SectorCategory.system;
			else if (m.chunkFlags & BTRFS_BLOCK_GROUP_METADATA)
				result.category = DiskMap.SectorCategory.metadata;
			else
				result.category = DiskMap.SectorCategory.data;
		}
		foreach_reverse (b; 0 .. flagNames.length)
			if (m.chunkFlags & (1UL << b))
				result.browserPath = result.browserPath.appendName(flagNames[b]);
		if ((m.chunkFlags & BTRFS_BLOCK_GROUP_DATA) == 0)
			result.haveInode = true; // Sampler won't even try
	}

	void handleMessage(ResultIgnoringOffsetMessage m)
	{
		cast(void) m; // empty message
		result.ignoringOffset = true;
	}

	void handleMessage(ResultInodeStartMessage m)
	{
		// Skip processing if this sample will be discarded anyway
		if (result.generation < currentGeneration)
			return;

		result.haveInode = true;
		result.havePath = false;
		result.inodeRoot = (m.rootID in globalRoots).enforce("Unknown inode root");
		// Check if this is a live (non-orphaned) tree
		if (!result.inodeRoot.isOrphan)
			result.hasNonOrphanInode = true;
	}

	void handleMessage(ResultInodeErrorMessage m)
	{
		if (result.generation < currentGeneration)
			return;
		allPaths ~= GlobalPath(result.inodeRoot.path, subPathRoot.appendError(m.error));
		result.category = DiskMap.SectorCategory.error;
	}

	void handleMessage(ResultMessage m)
	{
		if (result.generation < currentGeneration)
			return;
		result.havePath = true;
		allPaths ~= GlobalPath(result.inodeRoot.path, subPathRoot.appendPath(m.path));
	}

	void handleMessage(ResultInodeEndMessage m)
	{
		if (result.generation < currentGeneration)
			return;
		cast(void) m; // empty message
		if (!result.havePath)
			allPaths ~= GlobalPath(result.inodeRoot.path, subPathRoot.appendPath("\0NO_PATH"));
	}

	void handleMessage(ResultErrorMessage m)
	{
		if (result.generation < currentGeneration)
			return;
		import core.stdc.errno : ENOENT;
		allPaths ~= GlobalPath(null, subPathRoot.appendError(m.error));
		result.haveInode = true;
		// Detect UNUSED vs general error for disk map category
		if (m.error.errno == ENOENT && m.error.msg == "logical ino")
			result.category = DiskMap.SectorCategory.unused;
		else
			result.category = DiskMap.SectorCategory.error;
	}

	/// Get or create a sharing group for the given paths
	private static SharingGroup* saveSharingGroup(BrowserPath* root, GlobalPath[] paths, out bool isNew)
	{
		import std.experimental.allocator : makeArray, make;

		// Create a temporary group for lookup
		SharingGroup lookupGroup;
		lookupGroup.root = root;
		lookupGroup.paths = paths;
		auto groupKey = SharingGroup.Paths(&lookupGroup);

		auto existingGroupPtr = groupKey in sharingGroups;
		SharingGroup* group;

		if (existingGroupPtr)
		{
			// Reuse existing group
			group = existingGroupPtr.group;
			if (group.data.samples == 1)
				numSingleSampleGroups--;
			isNew = false;
		}
		else
		{
			// New set of paths - allocate and create new group
			auto persistentPaths = sharingGroupDataAllocator.makeArray!GlobalPath(paths.length);
			persistentPaths[] = paths[];
			auto pathData = sharingGroupDataAllocator.makeArray!(SharingGroup.PathData)(paths.length);
			pathData[] = SharingGroup.PathData.init;

			// Find the representative index
			size_t representativeIndex = size_t.max;
			if (persistentPaths.length > 0)
			{
				auto representativePath = selectRepresentativePath(persistentPaths);
				representativeIndex = persistentPaths.countUntil!(p => p is representativePath);
			}

			// Create the sharing group
			SharingGroup newGroupData;
			newGroupData.root = root;
			newGroupData.paths = persistentPaths;
			newGroupData.pathData = pathData.ptr;
			newGroupData.representativeIndex = representativeIndex;
			group = make!SharingGroup(sharingGroupAllocator);
			*group = newGroupData;

			// Add to HashSet for future deduplication
			sharingGroups.insert(SharingGroup.Paths(group));

			numSharingGroups++;
			numSingleSampleGroups++;

			isNew = true;
		}

		return group;
	}

	void handleMessage(ResultEndMessage m)
	{
		debug(check) checkState();
		scope(success) debug(check) checkState();

		processResult(m.duration);

		result = Result.init;
		allPaths.clear();
	}

	private void processResult(ulong duration)
	{
		// Discard samples from before the last deletion.
		// Such samples may contain paths that no longer exist.
		if (result.generation < currentGeneration)
			return;

		if (result.ignoringOffset)
		{
			if (!result.haveInode)
			{} // Same with or without BTRFS_LOGICAL_INO_ARGS_IGNORE_OFFSET
			else
			{
				result.browserPath = result.browserPath.appendName("\0UNREACHABLE");
				result.category = DiskMap.SectorCategory.unreachable;
			}
		}

		if (!result.haveInode)
			result.browserPath = result.browserPath.appendName("\0NO_INODE");

		// Detect orphaned tree references (all inodes from deleted subvolumes)
		if (result.haveInode && !result.hasNonOrphanInode && result.category == DiskMap.SectorCategory.data)
			result.category = DiskMap.SectorCategory.orphan;

		// For special nodes (METADATA, SYSTEM, etc.) with no filesystem paths,
		// construct a single artificial GlobalPath to represent the ownership.
		if (allPaths.peek().length == 0)
			allPaths ~= GlobalPath(null, &subPathRoot);

		auto pathsSlice = allPaths.peek();

		// Sort paths for consistent hashing/deduplication
		SharingGroup.sortPaths(pathsSlice);

		// Get or create sharing group
		bool isNewGroup;
		auto group = saveSharingGroup(result.browserPath, pathsSlice, isNewGroup);

		// Increment sector's unique group count for new sharing groups
		if (isNewGroup)
			diskMap.incrementSectorGroupCount(result.sampleIndex);

		// Populate BrowserPath tree from sharing group
		populateBrowserPathsFromSharingGroup(
			group,
			isNewGroup,
			1,  // Adding 1 sample
			(&result.offset)[0..1],
			duration
		);

		// Update sharing group's own sample counter.
		// This happens after populateBrowserPathsFromSharingGroup so that
		// group.data reflects the final state when the function returns.
		group.data.add(1, (&result.offset)[0..1], duration);

		// Record sample in disk map for visualization
		diskMap.recordSample(result.sampleIndex, result.category);

		// Track when this extent was last seen (shift existing values, add new at end)
		auto currentCounter = browserRoot.getSamples(SampleType.represented);
		foreach (i; 0 .. group.lastSeen.length)
			group.lastSeen[i] = i + 1 == group.lastSeen.length
				? currentCounter
				: group.lastSeen[i + 1];
	}

	void handleMessage(FatalErrorMessage m)
	{
		throw new Exception("Subprocess encountered a fatal error:\n" ~ cast(string)m.msg);
	}
}

/// Allocate fresh workers with parent-assigned seeds and one stable limit.
Subprocess[] configureSubprocesses(const Seed[] seeds, ulong* sampleLimit)
{
	assert(sampleLimit !is null);
	auto result = new Subprocess[seeds.length];
	foreach (i, ref subprocess; result)
	{
		subprocess.seed = seeds[i];
		subprocess.sampleLimit = sampleLimit;
	}
	return result;
}

/// Force-retire and discard every subprocess.
/// Does not wait: a worker stuck in a long uninterruptible ioctl only
/// receives SIGKILL once the ioctl returns. Returns the killed workers'
/// pids, which the caller must reap.
Pid[] forceTerminate(ref Subprocess[] subprocesses)
{
	Pid[] killed;
	foreach (ref subprocess; subprocesses)
	{
		subprocess.closeDescriptors();
		if (subprocess.pid !is Pid.init)
		{
			subprocess.pid.kill(SIGKILL);
			killed ~= subprocess.pid;
			subprocess.pid = Pid.init;
		}
	}
	subprocesses = null;
	return killed;
}

unittest
{
	resetSamplingState();
	expert = true;
	auto root = browserRootPtr;
	root.setMark(true);

	GlobalPath[] paths = [
		GlobalPath(null, subPathRoot.appendName("a")),
		GlobalPath(null, subPathRoot.appendName("b")),
	];
	Offset offset;
	void observe(SharingGroup* group, bool needsLinking)
	{
		populateBrowserPathsFromSharingGroup(
			group, needsLinking, 1, (&offset)[0 .. 1], 7);
		group.data.add(1, (&offset)[0 .. 1], 7);
	}

	bool isNew;
	auto group = Subprocess.saveSharingGroup(root, paths, isNew);
	assert(isNew);
	observe(group, isNew);
	group = Subprocess.saveSharingGroup(root, paths, isNew);
	assert(!isNew);
	observe(group, isNew);
	assert(root.getSamples(SampleType.represented) == 2);
	assert(root.getSamples(SampleType.exclusive) == 2);
	assert(root.getSamples(SampleType.shared_) == 4);
	assert(root.getDistributedSamples() == 2);
	assert(marked.getSamples(SampleType.exclusive) == 2);
	assert(markTotalSamples == 2);
	auto firstPath = group.pathData[0].path;
	auto secondPath = group.pathData[1].path;
	assert(firstPath.firstSharingGroup is group);
	assert(secondPath.firstSharingGroup is group);
	assert(numSharingGroups == 1);

	group = null;
	resetSamplingState();

	assert(browserRootPtr is root);
	assert(root.getEffectiveMark());
	assert(firstPath.firstSharingGroup is null);
	assert(secondPath.firstSharingGroup is null);
	assert(root.getSamples(SampleType.represented) == 0);
	assert(root.getSamples(SampleType.exclusive) == 0);
	assert(root.getSamples(SampleType.shared_) == 0);
	assert(root.getDistributedSamples() == 0);
	assert(marked.getSamples(SampleType.exclusive) == 0);
	assert(markTotalSamples == 0);

	group = Subprocess.saveSharingGroup(root, paths, isNew);
	assert(isNew);
	observe(group, isNew);
	assert(numSharingGroups == 1);
	assert(root.getSamples(SampleType.represented) == 1);
	assert(root.getSamples(SampleType.exclusive) == 1);
	assert(root.getSamples(SampleType.shared_) == 2);
	assert(root.getDistributedSamples() == 1);
	assert(group.pathData[0].path is firstPath);
	assert(group.pathData[1].path is secondPath);

	startRebuild();
	while (processRebuildStep())
	{}
	assert(root.getSamples(SampleType.represented) == 1);
	assert(root.getSamples(SampleType.exclusive) == 1);

	group = null;
	resetSamplingState();
	group = Subprocess.saveSharingGroup(root, paths, isNew);
	assert(isNew);
	observe(group, isNew);
	assert(root.getSamples(SampleType.represented) == 1);

	group = null;
	resetSamplingState();
	root.setMark(false);
	expert = false;
}

unittest
{
	resetSamplingState();
	expert = true;
	auto unreachable = browserRootPtr.appendName("\0UNREACHABLE");
	GlobalPath[] paths = [
		GlobalPath(null, subPathRoot.appendName("a")),
		GlobalPath(null, subPathRoot.appendName("a")),
		GlobalPath(null, subPathRoot.appendName("snapshot-1")),
		GlobalPath(null, subPathRoot.appendName("snapshot-1")),
		GlobalPath(null, subPathRoot.appendName("snapshot-2")),
		GlobalPath(null, subPathRoot.appendName("snapshot-2")),
	];
	bool isNew;
	auto group = Subprocess.saveSharingGroup(unreachable, paths, isNew);
	assert(isNew);
	Offset offset;
	populateBrowserPathsFromSharingGroup(group, isNew, 1, (&offset)[0 .. 1], 7);
	group.data.add(1, (&offset)[0 .. 1], 7);

	auto representative = group.pathData[group.representativeIndex].path;
	assert(unreachable.getSamples(SampleType.represented) == 1);
	assert(representative.getSamples(SampleType.represented) == 1);
	assert(representative.getDuration(SampleType.represented) ==
		unreachable.getDuration(SampleType.represented));
	assert(representative.getSamples(SampleType.shared_) == 2);
	import std.math : isClose;
	assert(isClose(representative.getDistributedSamples(), 2.0 / 6));
	auto seenAs = representative.collectSeenAs();
	assert(seenAs.total == 1);
	assert(seenAs.paths.length == 3);
	foreach (path, samples; seenAs.paths)
		assert(samples == 1);

	resetSamplingState();
	paths = [paths[0], paths[0]];
	group = Subprocess.saveSharingGroup(unreachable, paths, isNew);
	assert(isNew);
	populateBrowserPathsFromSharingGroup(group, isNew, 1, (&offset)[0 .. 1], 7);
	group.data.add(1, (&offset)[0 .. 1], 7);
	assert(group.pathData[0].path.getSamples(SampleType.exclusive) == 1);

	resetSamplingState();
	expert = false;
}

version (unittest)
{
	/// Add a sharing group with one sample.
	/// Params:
	///   root  = The node which `paths` are relative to.
	///   paths = The paths which use the extent; a path can use it more than once.
	private void addTestGroup(BrowserPath* root, string[] paths)
	{
		import std.array : array;
		auto globalPaths = paths.map!(path => GlobalPath(null, subPathRoot.appendPath(path))).array;
		SharingGroup.sortPaths(globalPaths);
		bool isNew;
		auto group = Subprocess.saveSharingGroup(root, globalPaths, isNew);
		assert(isNew);
		Offset offset;
		populateBrowserPathsFromSharingGroup(group, isNew, 1, (&offset)[0 .. 1], 7);
		group.data.add(1, (&offset)[0 .. 1], 7);
	}

	/// Change the prefer/ignore rules, as the P and I keys do.
	private void setTestRules(PathRule[] rules)
	{
		pathRules = rules;
		startRebuild();
		while (processRebuildStep())
		{}
	}

	/// Check that the represented samples of every directory in a tree are the sum of its children's.
	/// Params:
	///   node = The root of the tree.
	///   path = The path of `node`, with a trailing slash.
	/// Returns: The represented samples of each leaf that has any, by path.
	private ulong[string] getTestLeaves(BrowserPath* node, string path = null)
	{
		ulong[string] leaves;
		ulong total;
		for (auto child = node.firstChild; child; child = child.nextSibling)
		{
			auto childPath = path ~ child.name[].idup;
			auto samples = child.getSamples(SampleType.represented);
			total += samples;
			if (child.firstChild)
				foreach (leaf, leafSamples; getTestLeaves(child, childPath ~ "/"))
					leaves[leaf] = leafSamples;
			else
			if (samples)
				leaves[childPath] = samples;
		}
		assert(node.getSamples(SampleType.represented) == total,
			format!"%s has %d samples, but its children have %d"(
				path, node.getSamples(SampleType.represented), total));
		return leaves;
	}
}

// Deleting files moves their samples to the copies which still exist
unittest
{
	import std.array : array;

	/// Params:
	///   name      = Describes the case; must be unique.
	///   groups    = The paths of each sharing group.
	///   deletions = The paths which each deletion deletes together.
	///   excluded  = If set, delete using marks, with a negative mark on this path.
	///   expected  = The represented samples of each leaf that has any after the deletions.
	static void test(string name, string[][] groups, string[][] deletions, string excluded, ulong[string] expected)
	{
		foreach (testExpert; [false, true])
		{
			resetSamplingState();
			expert = testExpert;
			auto root = browserRootPtr.appendName("\0" ~ name ~ (expert ? " (expert)" : ""));
			foreach (group; groups)
				addTestGroup(root, group);

			foreach (items; deletions)
			{
				auto nodes = items.map!(item => root.appendPath!true(item)).array;
				if (excluded)
				{
					foreach (node; nodes)
						node.setMark(true);
					root.appendPath!true(excluded).setMark(false);
				}
				BrowserPath.remove(nodes, !!excluded);
			}

			auto leaves = getTestLeaves(root);
			assert(leaves == expected, format!"%s, expert=%s: %s"(name, expert, leaves));
			setTestRules(null);
			leaves = getTestLeaves(root);
			assert(leaves == expected, format!"%s, expert=%s, after rebuild: %s"(name, expert, leaves));
			root.setMark(false);
		}
		resetSamplingState();
		expert = false;
	}

	test("copy elsewhere",
		[["other"], ["d/x", "e/yy"]],
		[["d"]], null,
		["other": 1, "e/yy": 1]);
	test("copy in the same directory",
		[["other"], ["d/x", "d/yy"]],
		[["d"]], null,
		["other": 1, "\0DELETED": 1]);
	test("copy in the same file",
		[["other"], ["x", "x"]],
		[["x"]], null,
		["other": 1, "\0DELETED": 1]);
	test("copy in another deleted item",
		[["other"], ["e/z"], ["d/x", "e/yy"]],
		[["e", "d"]], null,
		["other": 1, "\0DELETED": 2]);
	test("copy in an earlier deletion",
		[["other"], ["e/z"], ["d/x", "e/yy"]],
		[["e"], ["d"]], null,
		["other": 1, "\0DELETED": 2]);
	test("groups which become equal",
		[["other"], ["d/z"], ["a", "d/x"], ["a", "d/yy"]],
		[["d"]], null,
		["other": 1, "a": 2, "\0DELETED": 1]);
	test("groups which became equal in an earlier deletion",
		[["other"], ["d/z"], ["a", "d/x"], ["a", "d/yy"]],
		[["d"], ["a"]], null,
		["other": 1, "\0DELETED": 3]);
	test("undiscovered copy in a partly kept directory",
		[["other"], ["d/kept/z"], ["d/x", "d/new/yy"]],
		[["d"]], "d/kept",
		["other": 1, "d/kept/z": 1, "\0DELETED": 1]);
	test("undiscovered copy in an excluded directory",
		[["other"], ["d/kept/z"], ["d/x", "d/kept/yy"]],
		[["d"]], "d/kept",
		["other": 1, "d/kept/z": 1, "d/kept/yy": 1]);
	test("second deletion creates the second child of a directory",
		[["other"], ["a", "d/x", "d/yyy"], ["d/x"]],
		[["a"], ["d/x"]], null,
		["other": 1, "d/yyy": 1, "\0DELETED": 1]);
}

// Random deletions give the same tree as computing it from the remaining paths
unittest
{
	import std.array : array;
	import std.math.operations : isClose;
	import std.random : Random, uniform;

	auto directories = ["a", "b", "a/c", "b/c", "b/c/d"];
	string[] files;
	foreach (directory; directories)
		foreach (file; ["f", "gg", "hhh"])
			files ~= directory ~ "/" ~ file;

	/// Returns: Whether `path` is `item` or below it. Everything is below `null`.
	static bool contains(string item, string path)
	{
		return !item || path == item || path.startsWith(item ~ "/");
	}

	foreach (seed; 0 .. 600)
	{
		auto rng = Random(seed);
		resetSamplingState();
		expert = seed % 2 == 1;
		auto root = browserRootPtr.appendName(format!"\0random %d"(seed));

		string[][] groups; // the remaining paths of each group, which has 1 sample
		string[] representatives; // the path which has the represented sample of each group
		foreach (_; 0 .. uniform(1, 6, rng))
		{
			string[] group;
			foreach (file; files)
				if (uniform(0, 3, rng) == 0)
					group ~= file;
			if (!group || groups.canFind(group))
				continue;
			groups ~= group;
			addTestGroup(root, group);
		}

		/// Compare every node with a calculation from `groups`.
		/// Params:
		///   when = Describes the last change.
		void check(string when)
		{
			representatives = null;
			foreach (group; groups)
			{
				auto paths = group.map!(path => GlobalPath(null, subPathRoot.appendPath(path))).array;
				representatives ~= paths.length ? group[selectRepresentativeIndex(paths)] : "\0DELETED";
				assert(root.appendPath!true(subPathRoot.appendPath(representatives[$ - 1])),
					format!"seed %d, %s: no node for %s"(seed, when, representatives[$ - 1]));
			}

			void checkNode(BrowserPath* node, string path)
			{
				ulong[SampleType] expected = [SampleType.represented: 0, SampleType.shared_: 0, SampleType.exclusive: 0];
				double distributed = 0;
				foreach (i, group; groups)
				{
					auto paths = group ? group : ["\0DELETED"];
					auto here = paths.count!(p => contains(path, p));
					expected[SampleType.represented] += contains(path, representatives[i]);
					expected[SampleType.shared_    ] += here;
					expected[SampleType.exclusive  ] += here == paths.length;
					distributed += double(here) / paths.length;
				}

				void compare(T)(string what, T got, T wanted, bool ok)
				{
					assert(ok, format!"seed %d, %s: %s has %s %s, expected %s"(seed, when, path, got, what, wanted));
				}
				foreach (type, wanted; expected)
					if (expert || type == SampleType.represented)
					{
						auto got = node.getSamples(type);
						compare(format!"%s samples"(type), got, wanted, got == wanted);
						auto duration = node.getDuration(type);
						compare(format!"%s duration"(type), duration, wanted * 7, duration == wanted * 7);
					}
				if (expert)
				{
					auto got = node.getDistributedSamples();
					compare("distributed samples", got, distributed, isClose(got, distributed, 1e-9, 1e-9));
				}

				for (auto child = node.firstChild; child; child = child.nextSibling)
					checkNode(child, (path ? path ~ "/" : null) ~ child.name[].idup);
			}
			checkNode(root, null);
		}

		check("before deleting");
		foreach (deletion; 0 .. 4)
		{
			// Comparing with a baseline adds nodes without samples
			if (uniform(0, 3, rng) == 0)
				root.appendPath(subPathRoot.appendPath(files[uniform(0, $, rng)])).updateStructure();

			// Mostly delete representatives, because that moves samples to other files
			auto candidates = [directories, files, representatives, representatives][uniform(0, $, rng)];
			if (!candidates.length)
				continue;
			auto item = candidates[uniform(0, $, rng)];
			if (item == "\0DELETED")
				continue;
			auto node = root.appendPath!true(subPathRoot.appendPath(item));
			if (!node)
				continue;

			// Sometimes delete using marks, with a negative mark on something in the item
			auto excluded = files[uniform(0, $, rng)];
			auto excludedNode = root.appendPath!true(subPathRoot.appendPath(excluded));
			auto useMarks = excludedNode && excluded != item && contains(item, excluded);
			if (useMarks)
			{
				node.setMark(true);
				excludedNode.setMark(false);
			}
			BrowserPath.remove([node], useMarks);
			foreach (ref group; groups)
				group = group.filter!(path => !contains(item, path) || (useMarks && path == excluded)).array;
			check(format!"after deletion %d (%s, excluded: %s)"(deletion, item, useMarks ? excluded : null));
			root.setMark(false);

			if (uniform(0, 2, rng))
			{
				auto rule = parsePathPattern("/fs/" ~ directories[uniform(0, $, rng)], "/fs");
				setTestRules([PathRule(PathRule.Type.prefer, rule)]);
				check(format!"after the rule change following deletion %d"(deletion));
			}
		}
		pathRules = null;
	}
	resetSamplingState();
	expert = false;
}

// An import doesn't have the rules that chose the representative of a group,
// so deleting another path of the group doesn't choose again
unittest
{
	resetSamplingState();
	auto root = browserRootPtr.appendName("\0keep representative");
	pathRules = [PathRule(PathRule.Type.prefer, parsePathPattern("/fs/b", "/fs"))];
	addTestGroup(root, ["other"]);
	addTestGroup(root, ["a/x", "b/yy", "c/zz"]);
	pathRules = null;

	root.appendPath(subPathRoot.appendPath("c/zz"));
	BrowserPath.remove([root.appendPath!true("c")], false);
	assert(getTestLeaves(root) == ["other": 1UL, "b/yy": 1]);
	resetSamplingState();
}

// Deletion works after a rule change has moved samples to another copy
unittest
{
	auto preferB = [PathRule(PathRule.Type.prefer, parsePathPattern("/fs/b", "/fs"))];
	foreach (testExpert; [false, true])
		foreach (deleted; ["a", "b"])
		{
			resetSamplingState();
			expert = testExpert;
			auto root = browserRootPtr.appendName(format!"\0rules, delete %s, expert=%s"(deleted, expert));
			addTestGroup(root, ["other"]);
			addTestGroup(root, ["a/x", "b/yy"]);
			assert(getTestLeaves(root) == ["other": 1UL, "a/x": 1]);
			setTestRules(preferB);
			assert(getTestLeaves(root) == ["other": 1UL, "b/yy": 1]);

			BrowserPath.remove([root.appendPath!true(deleted)], false);
			auto remaining = deleted == "a" ? "b/yy" : "a/x";
			assert(getTestLeaves(root) == ["other": 1UL, remaining: 1]);
			setTestRules(null);
			assert(getTestLeaves(root) == ["other": 1UL, remaining: 1]);
		}

	resetSamplingState();
	expert = false;
}

unittest
{
	import core.sys.posix.sys.wait : WIFSIGNALED, WTERMSIG, waitpid;
	import std.stdio : File;

	ulong sampleLimit = 123;
	auto subprocesses = new Subprocess[2];
	auto oldPids = new Pid[subprocesses.length];

	foreach (i, ref subprocess; subprocesses)
	{
		subprocess.sampleLimit = &sampleLimit;
		subprocess.pipe = .pipe();
		subprocess.socket = new Socket(
			cast(socket_t) subprocess.pipe.readEnd.fileno.dup,
			AddressFamily.UNSPEC);
		subprocess.socket.blocking = false;
		File childWriteEnd;
		childWriteEnd.fdopen(subprocess.pipe.writeEnd.fileno.dup, "wb");
		subprocess.pid = spawnProcess(
			["/bin/sh", "-c", "exec sleep 600"],
			stdin,
			childWriteEnd,
		);
		oldPids[i] = subprocess.pid;
	}
	subprocesses[0].pause(true);

	auto killed = forceTerminate(subprocesses);

	assert(subprocesses is null);
	assert(killed == oldPids);
	foreach (pid; killed)
	{
		int status;
		assert(waitpid(pid.processID, &status, 0) == pid.processID);
		assert(WIFSIGNALED(status) && WTERMSIG(status) == SIGKILL);
	}
}

unittest
{

	void appendHeader(ref ubyte[] data, size_t type, size_t bodyLength)
	{
		Header header = Header(Header.sizeof + bodyLength, type);
		data ~= header.asBytes;
	}
	void appendResultStart(ref ubyte[] data, ResultStartMessage message)
	{
		appendHeader(data, 2, ResultStartMessage.sizeof);
		data ~= message.asBytes;
	}
	void appendResultError(ref ubyte[] data, btdu.proto.Error error)
	{
		appendHeader(data, 8, size_t.sizeof + error.msg.length + int.sizeof +
			size_t.sizeof + error.path.length);
		size_t length = error.msg.length;
		data ~= length.asBytes;
		data ~= cast(const(ubyte)[]) error.msg;
		data ~= error.errno.asBytes;
		length = error.path.length;
		data ~= length.asBytes;
		data ~= cast(const(ubyte)[]) error.path;
	}
	void appendResultEnd(ref ubyte[] data, ResultEndMessage message)
	{
		appendHeader(data, 9, ResultEndMessage.sizeof);
		data ~= message.asBytes;
	}
	void openInputPipe(ref Subprocess subprocess)
	{
		subprocess.pipe = .pipe();
		subprocess.socket = new Socket(cast(socket_t) subprocess.pipe.readEnd.fileno.dup,
			AddressFamily.UNSPEC);
		subprocess.socket.blocking = false;
	}
	void receive(ref Subprocess subprocess, ubyte[] data)
	{
		auto written = write(subprocess.pipe.writeEnd.fileno, data.ptr, data.length);
		assert(written == data.length);
		while (subprocess.handleInput()) {}
	}

	resetSamplingState();
	totalSize = 1;
	ulong sampleLimit = ulong.max;
	auto oldWorkers = configureSubprocesses([cast(Seed) 42], &sampleLimit);
	assert(oldWorkers[0].seed == cast(Seed) 42);
	assert(oldWorkers[0].sampleLimit is &sampleLimit);
	openInputPipe(oldWorkers[0]);

	ubyte[] oldInput;
	appendResultStart(oldInput, ResultStartMessage(0, Offset(0), 0, currentGeneration));
	appendResultError(oldInput, btdu.proto.Error("old", 0, ""));
	appendResultEnd(oldInput, ResultEndMessage(1));
	receive(oldWorkers[0], oldInput[0 .. $ - 1]);
	assert(oldWorkers[0].bufEnd > oldWorkers[0].bufStart);
	assert(oldWorkers[0].result != Subprocess.Result.init);
	assert(oldWorkers[0].allPaths.peek().length == 1);
	assert(browserRoot.getSamples(SampleType.represented) == 0);

	auto retired = oldWorkers;
	auto savedSeed = retired[0].seed;
	auto savedLimit = retired[0].sampleLimit;
	foreach (pid; forceTerminate(oldWorkers))
		pid.wait();
	assert(oldWorkers is null);
	assert(browserRoot.getSamples(SampleType.represented) == 0);

	auto freshWorkers = new Subprocess[1];
	freshWorkers[0].seed = savedSeed;
	freshWorkers[0].sampleLimit = savedLimit;
	assert(freshWorkers[0].buf is null);
	assert(freshWorkers[0].bufStart == 0 && freshWorkers[0].bufEnd == 0);
	assert(freshWorkers[0].result == Subprocess.Result.init);
	assert(freshWorkers[0].allPaths.peek().length == 0);
	openInputPipe(freshWorkers[0]);
	ubyte[] freshInput;
	appendResultStart(freshInput, ResultStartMessage(0, Offset(0), 0, currentGeneration));
	appendResultError(freshInput, btdu.proto.Error("fresh", 0, ""));
	appendResultEnd(freshInput, ResultEndMessage(1));
	receive(freshWorkers[0], freshInput);
	assert(browserRoot.getSamples(SampleType.represented) == 1);
	assert(freshWorkers[0].result == Subprocess.Result.init);
	assert(freshWorkers[0].allPaths.peek().length == 0);
	freshWorkers[0].closeDescriptors();
	retired[0].terminate();

	resetSamplingState();
}

private SubPath* appendError(ref SubPath path, ref btdu.proto.Error error)
{
	auto result = &path;

	import core.stdc.errno : ENOENT;
	if (&path == &subPathRoot && error.errno == ENOENT && error.msg == "logical ino")
		return result.appendName("\0UNUSED");

	result = result.appendName("\0ERROR");
	result = result.appendName(error.msg);
	if (error.errno || error.path.length)
	{
		result = result.appendName(getErrno(error.errno).name);
		if (error.path.length)
		{
			auto errorPath = error.path;
			if (!errorPath.skipOver("/"))
				debug assert(false, "Non-absolute path: " ~ errorPath);
			result = result.appendPath(errorPath);
		}
	}
	return result;
}
