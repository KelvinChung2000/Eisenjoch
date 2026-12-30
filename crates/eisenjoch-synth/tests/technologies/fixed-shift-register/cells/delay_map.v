module \$delay #(parameter DEPTH = 4) (input CLK, D, output Q);
	generate
		if (DEPTH == 4)
			DELAY4 _TECHMAP_REPLACE_ (.C(CLK), .D(D), .Q(Q));
		else
			DELAY8 _TECHMAP_REPLACE_ (.C(CLK), .D(D), .Q(Q));
	endgenerate
endmodule
