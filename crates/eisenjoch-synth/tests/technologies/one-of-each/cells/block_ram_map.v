module \$block_ram (
	input CLK, WE, RE,
	input [9:0] ADDR_W, ADDR_R,
	input [15:0] WD,
	output [15:0] RD
);
	RAM1K16 _TECHMAP_REPLACE_ (
		.C(CLK), .WE(WE), .RE(RE), .WA(ADDR_W), .RA(ADDR_R), .D(WD), .Q(RD)
	);
endmodule
