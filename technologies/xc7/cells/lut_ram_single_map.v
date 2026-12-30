/*
 *  yosys -- Yosys Open SYnthesis Suite
 *
 *  Copyright (C) 2012  Claire Xenia Wolf <claire@yosyshq.com>
 *
 *  Permission to use, copy, modify, and/or distribute this software for any
 *  purpose with or without fee is hereby granted, provided that the above
 *  copyright notice and this permission notice appear in all copies.
 *
 *  THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
 *  WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
 *  MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
 *  ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
 *  WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
 *  ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
 *  OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
 *
 */

module \$lut_ram_single #(
	parameter ADDRESS = 5, WIDTH = 8,
	parameter [(WIDTH << ADDRESS)-1:0] CONTENTS = 0
) (
	input CLK, WE,
	input [ADDRESS-1:0] ADDR_A,
	input [WIDTH-1:0] WD,
	output [WIDTH-1:0] RD_A
);
	function [63:0] pairs(input integer low);
		integer i;
		for (i = 0; i < 32; i = i + 1) pairs[2 * i +: 2] = CONTENTS[i * WIDTH + low +: 2];
	endfunction

	generate case (ADDRESS)
	5: RAM32M #(
		.INIT_A(pairs(6)), .INIT_B(pairs(4)), .INIT_C(pairs(2)), .INIT_D(pairs(0))
	) _TECHMAP_REPLACE_ (
		.ADDRA(ADDR_A), .ADDRB(ADDR_A), .ADDRC(ADDR_A), .ADDRD(ADDR_A),
		.DOA(RD_A[7:6]), .DOB(RD_A[5:4]), .DOC(RD_A[3:2]), .DOD(RD_A[1:0]),
		.DIA(WD[7:6]), .DIB(WD[5:4]), .DIC(WD[3:2]), .DID(WD[1:0]),
		.WE(WE), .WCLK(CLK)
	);
	6: RAM64X1S #(
		.INIT(CONTENTS)
	) _TECHMAP_REPLACE_ (
		.A0(ADDR_A[0]), .A1(ADDR_A[1]), .A2(ADDR_A[2]), .A3(ADDR_A[3]), .A4(ADDR_A[4]), .A5(ADDR_A[5]),
		.D(WD), .O(RD_A),
		.WE(WE), .WCLK(CLK)
	);
	7: RAM128X1S #(
		.INIT(CONTENTS)
	) _TECHMAP_REPLACE_ (
		.A0(ADDR_A[0]), .A1(ADDR_A[1]), .A2(ADDR_A[2]), .A3(ADDR_A[3]), .A4(ADDR_A[4]), .A5(ADDR_A[5]), .A6(ADDR_A[6]),
		.D(WD), .O(RD_A),
		.WE(WE), .WCLK(CLK)
	);
	8: RAM256X1S #(
		.INIT(CONTENTS)
	) _TECHMAP_REPLACE_ (
		.A(ADDR_A), .D(WD), .O(RD_A),
		.WE(WE), .WCLK(CLK)
	);
	endcase endgenerate
endmodule
